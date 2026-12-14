// Based on Vencord's AddAttachments by Lumap https://github.com/lumap, GPL-3.0-or-later
// https://github.com/Vendicated/Vencord/tree/main/src/plugins/addAttachments
// same idea and same upload flow, just rewritten for sunbird since it can't do DOM stuff

use std::cell::RefCell;

use sunbird::plugin::{
   commands::{
      Command,
      CommandOption,
      CommandShape,
      File,
      Invocation,
      OptionKind,
      OptionValue,
      Outcome,
      declare_command,
   },
   discord::get,
   discord_write::{
      Write,
      WriteMethod,
      send,
   },
   entities::{
      Message,
      MessageFlags,
   },
   host::{
      current_user,
      defer,
      now,
      running_on,
      sleep,
   },
   http::{
      Method as HttpMethod,
      Request as HttpRequest,
      fetch,
   },
   json::Value,
   stores::find_message,
   native::{
      call,
      load,
   },
   types::{
      Icon,
      Place,
      Platform,
   },
   ui::{
      Action,
      Choice,
      MessageAction,
      Decorator,
      Rendered,
      add_message_action,
      decorate,
      insert_composer,
      toast,
   },
};
use sunbird_sdk::Decoration;

// discord caps a message at 10 files and just throws a useless 400 if you go over
const MAX: usize = 10;

// pick expires after 5 min so you don't come back from afk and nuke some random old message
const PICK_TTL: u64 = 300000;

const PICK: u32 = 1;
const ATTACH: u32 = 2;
const POLL: u32 = 3;
const KEEP: u32 = 5;

// sunbird has no file picker for plugins so these little libs open the system one for us
const BASE: &str = "https://raw.githubusercontent.com/proimpacts/add-attachments/main/dist/";

// file and its sha256, sunbird won't load it if the hash doesn't match
fn lib_for(p: Platform) -> Option<(String, &'static str)> {
   let (file, sha) = match p {
      Platform::Windows => ("add-attachments-windows-x86_64.dll", "c384190ba04053eb57721ae89380a0ee70646d574730d67defb265ac1e436fa8"),
      Platform::Linux => ("add-attachments-linux-x86_64.so", "9f105d1dfa834bac0200ec2efbe800381c2cf72c39ec71144c1d2b4a57e5a76f"),
      Platform::Macos => ("add-attachments-macos.dylib", "11c59112dc1e04d6b6246d4e3cd2dd919eed0b535c9c01e9499e5fe82b1f9f2e"),
      _ => return None,
   };
   Some((format!("{BASE}{file}"), sha))
}

#[derive(Clone, Copy)]
struct Target {
   channel: u64,
   msg:     u64,
   at:      u64,
}

// don't touch, if these get dropped sunbird rips everything back out
struct Held {
   _action: Action,
   _keep:   Option<Decorator>,
   _cmd:    Command,
}

thread_local! {
   static HELD: RefCell<Option<Held>> = const { RefCell::new(None) };
   static TARGET: RefCell<Option<Target>> = const { RefCell::new(None) };
   static LIB: RefCell<Option<u32>> = const { RefCell::new(None) };
   // ids we already checked: (channels, not channels)
   static KNOWN: RefCell<(std::collections::HashSet<u64>, std::collections::HashSet<u64>)> = RefCell::new(Default::default());
}

// only your own normal messages and replies, voice messages are out because editing fucks up the waveform
fn editable(msg: &Message) -> bool {
   let me = current_user();
   if me.is_none() {
      return false;
   }
   if msg.author().and_then(|a| a.id()) != me {
      return false;
   }
   if msg.flags().contains(MessageFlags::IS_VOICE_MESSAGE) == true {
      return false;
   }
   let t = msg.json().get("type").and_then(|t| t.integer()).unwrap_or(0);
   t == 0 || t == 19
}

// we build the json by hand so one quote in a filename would break everything
fn quote(s: &str) -> String {
   let mut out = String::from("\"");
   for c in s.chars() {
      if c == '"' {
         out += "\\\"";
      } else if c == '\\' {
         out += "\\\\";
      } else if (c as u32) < 0x20 {
         out += &format!("\\u{:04x}", c as u32);
      } else {
         out.push(c);
      }
   }
   out += "\"";
   out
}

fn plural(n: usize, word: &str) -> String {
   if n == 1 {
      return format!("1 {word}");
   }
   format!("{} {}s", n, word)
}

// users can't GET one message directly so around= with limit 1 does the trick
async fn current(channel: u64, msg: u64) -> Result<Vec<String>, String> {
   let res = get(format!("/channels/{channel}/messages?around={msg}&limit=1"))
      .await
      .map_err(|e| format!("{e:?}"))?;
   if res.status != 200 {
      return Err(format!("couldn't load the message, HTTP {}", res.status));
   }
   let list = Value::parse(&res.body).ok_or("discord sent back junk")?;
   let mut found = None;
   for m in list.items() {
      if m.get("id").and_then(|id| id.unsigned()) == Some(msg) {
         found = Some(m);
         break;
      }
   }
   let Some(found) = found else {
      return Err("that message is gone, did you delete it?".to_string());
   };
   let mut out = vec![];
   for a in found.get("attachments").map(|a| a.items()).unwrap_or_default() {
      let Some(id) = a.get("id").and_then(|id| id.text()) else { continue };
      out.push(id);
   }
   Ok(out)
}

// discord won't take bytes in the edit anymore so it's slots, then google, then edit, stupid but that's how vencord does it too
async fn upload(channel: u64, files: &[File]) -> Result<Vec<String>, String> {
   let mut wanted = String::new();
   for i in 0..files.len() {
      if i > 0 {
         wanted += ",";
      }
      wanted += &format!(
         r#"{{"id":"{}","filename":{},"file_size":{},"is_clip":false}}"#,
         i,
         quote(&files[i].filename),
         files[i].bytes.len()
      );
   }
   let res = send(Write {
      method: WriteMethod::Post,
      path:   format!("/channels/{channel}/attachments"),
      body:   Some(format!(r#"{{"files":[{wanted}]}}"#)),
   })
   .await
   .map_err(|e| format!("{e:?}"))?;
   if res.status < 200 || res.status >= 300 {
      return Err(format!("discord said no to the upload, HTTP {}", res.status));
   }
   let body = Value::parse(&res.body).ok_or("discord sent back junk")?;
   let slots = body.get("attachments").map(|a| a.items()).unwrap_or_default();
   if slots.len() != files.len() {
      return Err("discord gave back the wrong number of slots wtf".to_string());
   }

   let mut done = vec![];
   for i in 0..slots.len() {
      let slot = &slots[i];
      let file = &files[i];
      let url = slot.get("upload_url").and_then(|u| u.text()).ok_or("no upload url??")?;
      let name = slot.get("upload_filename").and_then(|u| u.text()).ok_or("no upload name??")?;
      let id = match slot.get("id").and_then(|id| id.integer()) {
         Some(id) => id.to_string(),
         None => i.to_string(),
      };
      // google checks the content type against what discord signed and 403s if it's off
      let put = fetch(HttpRequest {
         method:  HttpMethod::Put,
         url:     url.clone(),
         headers: vec![("Content-Type".to_string(), file.content_type.clone())],
         body:    Some(file.bytes.clone()),
      })
      .await
      .map_err(|e| format!("{e:?}"))?;
      if put.status < 200 || put.status >= 300 {
         return Err(format!("uploading {} failed, HTTP {}", file.filename, put.status));
      }
      done.push(format!(
         r#"{{"id":"{}","filename":{},"uploaded_filename":{}}}"#,
         id,
         quote(&file.filename),
         quote(&name)
      ));
   }
   Ok(done)
}

// the edit replaces the whole file list so the old ones have to go in too or discord deletes them
async fn patch(channel: u64, msg: u64, old: &[String], new: Vec<String>) -> Result<(), String> {
   let mut all: Vec<String> = old.iter().map(|id| format!(r#"{{"id":{}}}"#, quote(id))).collect();
   all.extend(new);
   let res = send(Write {
      method: WriteMethod::Patch,
      path:   format!("/channels/{}/messages/{}", channel, msg),
      body:   Some(format!(r#"{{"attachments":[{}]}}"#, all.join(","))),
   })
   .await
   .map_err(|e| format!("{e:?}"))?;
   if res.status >= 200 && res.status < 300 {
      return Ok(());
   }
   // no text and no files isn't a message anymore so discord tells you to fuck off
   if res.status == 400 {
      return Err("discord refused it, a message can't have no text and no files".to_string());
   }
   Err(format!("the edit didn't go thru, HTTP {}", res.status))
}

async fn attach(target: Target, files: Vec<File>) -> Result<usize, String> {
   let old = current(target.channel, target.msg).await?;
   // same limit check vencord does before uploading anything
   if old.len() + files.len() > MAX {
      if old.len() >= 10 {
         return Err("You cannot add more attachments to this message.".to_string());
      }
      return Err(format!("You can only add {} to this message.", plural(10 - old.len(), "more attachment")));
   }
   let new = upload(target.channel, &files).await?;
   patch(target.channel, target.msg, &old, new).await?;
   Ok(files.len())
}

// just one file option, desktop opens a picker per option and cancelling any of them kills the whole damn command
fn shape() -> CommandShape {
   CommandShape::Options(vec![CommandOption {
      name: "file".to_string(),
      description: "The file to add to the message you picked".to_string(),
      kind: OptionKind::Attachment,
      required: true,
      ..Default::default()
   }])
}

// discord wants a content type for the upload and google 403s if it doesn't match, so guess it from the extension
fn content_type(name: &str) -> String {
   let ext = name.rsplit('.').next().unwrap_or("").to_lowercase();
   let t = match ext.as_str() {
      "png" => "image/png",
      "jpg" | "jpeg" => "image/jpeg",
      "gif" => "image/gif",
      "webp" => "image/webp",
      "mp4" => "video/mp4",
      "webm" => "video/webm",
      "mov" => "video/quicktime",
      "mp3" => "audio/mpeg",
      "ogg" => "audio/ogg",
      "wav" => "audio/wav",
      "txt" => "text/plain",
      "pdf" => "application/pdf",
      "zip" => "application/zip",
      _ => "application/octet-stream",
   };
   t.to_string()
}

// one toast while it uploads and that's it, the file showing up on the message is the success message
async fn run(target: Target, files: Vec<File>) {
   toast("Uploading...");
   match attach(target, files).await {
      Ok(_) => {
         TARGET.set(Some(Target { at: now(), ..target }));
      },
      Err(why) => toast(&format!("Couldn't add it: {why}")),
   }
}

// opens the system picker thru the lib. None means no lib so fall back to /attach
fn picked() -> Option<Option<File>> {
   let lib = LIB.with_borrow(|l| *l)?;
   let Ok(out) = call(lib, "pick_file", &[]) else { return None };
   // nothing back means you hit cancel
   let Some(out) = out else { return Some(None) };
   if out.is_empty() {
      return Some(None);
   }
   // linux box with no zenity or kdialog or anything, so /attach it is
   if out == [1] {
      return None;
   }
   let Some(zero) = out.iter().position(|&b| b == 0) else { return Some(None) };
   let filename = String::from_utf8_lossy(&out[..zero]).to_string();
   let bytes = out[zero + 1..].to_vec();
   if bytes.is_empty() {
      toast(&format!("{filename} is empty or over 25 MB"));
      return Some(None);
   }
   Some(Some(File { content_type: content_type(&filename), filename, bytes }))
}

// discord rate limits these lookups, so if it says slow down wait what it asks once and retry
async fn ask(path: String) -> Option<(u16, String)> {
   for _ in 0..2 {
      let res = get(path.clone()).await.ok()?;
      if res.status != 429 {
         return Some((res.status, res.body));
      }
      let wait = Value::parse(&res.body).and_then(|v| v.get("retry_after")?.number()).unwrap_or(1.0);
      sleep((wait * 1000.0).min(5000.0) as u32 + 50).await;
   }
   None
}

// where the edit box keeps the channel moves around between messages, so ask discord which of the
// ids are channels. ones we already know go first and ones that weren't don't get asked again,
// that way repeat uploads barely hit discord at all
async fn channels(hint: u64, ids: &[u64]) -> Vec<u64> {
   let mut out = vec![];
   if hint != 0 {
      out.push(hint);
   }
   let known = KNOWN.with_borrow(|k| k.clone());
   for &id in ids {
      if known.0.contains(&id) && !out.contains(&id) {
         out.push(id);
      }
   }
   for &id in ids {
      if out.contains(&id) || known.1.contains(&id) {
         continue;
      }
      match ask(format!("/channels/{id}")).await {
         Some((200, _)) => {
            KNOWN.with_borrow_mut(|k| k.0.insert(id));
            out.push(id);
         },
         Some(_) => {
            KNOWN.with_borrow_mut(|k| k.1.insert(id));
         },
         None => {},
      }
   }
   out
}

// finds which channel and message you're editing. the edit box only opens on your own messages
// so the first id that's your message is the one. checks what discord just drew in chat first,
// that's local so no network and no rate limit, the api is only a backup
async fn which_target(hint: u64, ids: &[u64]) -> Option<(u64, u64)> {
   let me = current_user()?;
   // every id the lib found, checked against what discord has locally. free, so check them all.
   // your own message in the channel the edit box is in wins, any of yours is the backup
   // the spot the edit box keeps "the channel" in sometimes holds the message itself instead, so
   // that value gets checked as a message first, then everything else
   let mut backup = None;
   let order = std::iter::once(hint).filter(|&h| h != 0).chain(ids.iter().copied().filter(|&id| id != hint));
   for id in order {
      let Some(m) = find_message(id).await else { continue };
      if m.author().and_then(|a| a.id()) != Some(me) {
         continue;
      }
      let Some(channel) = m.channel() else { continue };
      // the hint itself being your message, or your message in the hint channel, is the one
      if hint == 0 || id == hint || channel == hint {
         return Some((channel, id));
      }
      backup.get_or_insert((channel, id));
   }
   if backup.is_some() {
      return backup;
   }
   // the api costs requests so only the first few
   let few = &ids[..ids.len().min(12)];
   for channel in channels(hint, few).await {
      if let Some(msg) = which_msg(channel, ids).await {
         return Some((channel, msg));
      }
   }
   None
}

// asks discord which of the ids is your own message in that channel
async fn which_msg(channel: u64, ids: &[u64]) -> Option<u64> {
   let me = current_user()?;
   for &id in ids {
      if id == channel {
         continue;
      }
      let Some((200, body)) = ask(format!("/channels/{channel}/messages?around={id}&limit=1")).await else { continue };
      let Some(list) = Value::parse(&body) else { continue };
      for m in list.items() {
         let same = m.get("id").and_then(|v| v.unsigned()) == Some(id);
         let mine = m.get("author").and_then(|a| a.get("id")).and_then(|v| v.unsigned()) == Some(me);
         if same && mine {
            return Some(id);
         }
      }
   }
   None
}

// the lib grabs ctrl+v and + picks in the edit box, this picks up what it grabbed every 300ms
fn poll() -> Option<(u64, Vec<u64>, Vec<File>)> {
   let lib = LIB.with_borrow(|l| *l)?;
   let Ok(Some(out)) = call(lib, "take_paste", &[]) else { return None };
   if out.len() < 15 {
      return None;
   }
   let u64_at = |o: usize| out.get(o..o + 8).map(|b| u64::from_le_bytes(b.try_into().unwrap())).unwrap_or(0);
   let channel = u64_at(1);
   let n = u16::from_le_bytes([out[9], out[10]]) as usize;
   let ids: Vec<u64> = (0..n).map(|i| u64_at(11 + i * 8)).collect();
   let mut at = 11 + n * 8;
   let Some(count) = out.get(at..at + 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()) as usize) else { return None };
   at += 4;
   let mut chunk = || -> Option<Vec<u8>> {
      let len = u32::from_le_bytes(out.get(at..at + 4)?.try_into().ok()?) as usize;
      let part = out.get(at + 4..at + 4 + len)?.to_vec();
      at += 4 + len;
      Some(part)
   };
   let mut files = vec![];
   for _ in 0..count {
      let (Some(name), Some(ctype), Some(bytes)) = (chunk(), chunk(), chunk()) else { break };
      let filename = String::from_utf8_lossy(&name).to_string();
      let mut ctype = String::from_utf8_lossy(&ctype).to_string();
      if ctype.is_empty() {
         ctype = content_type(&filename);
      }
      files.push(File { filename, content_type: ctype, bytes });
   }
   (!files.is_empty()).then_some((channel, ids, files))
}

fn start_attach() {
   let t = TARGET.with_borrow(|t| *t);
   if t.is_some() && now() - t.unwrap().at < PICK_TTL {
      // plugins can't open a file picker so we type the command and let discord do it
      let _ = insert_composer("/attach ");
      toast("Press Enter to pick a file");
   } else {
      toast("Open the menu on your message and hit Add Attachments first");
   }
}

struct AddAttachments;

#[sunbird_sdk::plugin(
   grants: [gateway, discord_write, http, native],
   description: "Add attachments to messages you already sent",
   version: "1.0",
   author: "proimpacts",
)]
impl Plugin for AddAttachments {
   async fn init() -> Result<(), String> {
      let row = |icon| MessageAction {
         row:         Choice { label: "Add Attachments".to_string(), icon, danger: false },
         priority:    0,
         conditional: true,
         children:    vec![],
      };
      // same button vencord puts on your messages. idk if Upload is a real icon name so fall back to no icon
      let action = match add_message_action(PICK, &row(Some(Icon::Mana("Upload".to_string())))) {
         Ok(a) => a,
         Err(_) => add_message_action(PICK, &row(None)).map_err(|e| e.name().to_string())?,
      };
      let cmd = declare_command(
         ATTACH,
         "attach",
         "Adds a file to the message you picked with Add Attachments",
         None,
         &shape(),
      )
      .map_err(|e| format!("{e:?}"))?;
      // draws nothing, it's only here because desktop only remembers drawn messages while some
      // plugin decorates them, and that memory is how we find the message you're editing
      let keep = decorate(KEEP, Decoration::MessageContent.name(), 0).ok();
      HELD.set(Some(Held { _action: action, _keep: keep, _cmd: cmd }));
      // phones don't get a lib so they stay on /attach
      if let Some((url, sha)) = lib_for(running_on()) {
         if let Ok(id) = load(url, sha.to_string()).await {
            LIB.set(Some(id));
            defer(POLL, 0);
         }
      }
      Ok(())
   }

   async fn deferred(tag: u32, _id: u64) {
      if tag != POLL {
         return;
      }
      sleep(300).await;
      if let Some((channel, ids, files)) = poll() {
         match which_target(channel, &ids).await {
            // found the message you're editing, add it right now like vencord does
            Some((channel, msg)) => run(Target { channel, msg, at: now() }, files).await,
            // never ask you to edit the text, just say it didn't work so you can try again
            None => toast("Couldn't tell which message you're editing, try again"),
         }
      }
      defer(POLL, 0);
   }

   fn render(_tag: u32, _id: u64) -> Option<Rendered> {
      None
   }

   // same checks vencord does in canAddAttachments
   fn action_visible(_tag: u32, msg: &Message) -> bool {
      editable(msg) && msg.attachments().len() < MAX
   }

   async fn message_action(_tag: u32, _child: Option<u32>, msg: &Message) {
      let channel = msg.channel();
      let id = msg.id();
      if channel.is_none() || id.is_none() {
         toast("Couldn't tell which message that was");
         return;
      }
      let target = Target { channel: channel.unwrap(), msg: id.unwrap(), at: now() };
      TARGET.set(Some(target));
      match picked() {
         Some(Some(file)) => run(target, vec![file]).await,
         Some(None) => {},
         None => start_attach(),
      }
   }

   // replies get dropped after the file picker on desktop so everything is a toast like vencord
   async fn invoked(_tag: u32, call: Invocation, place: Place) -> Outcome {
      let target = TARGET.with_borrow(|t| *t);
      if target.is_none() || now() - target.unwrap().at >= PICK_TTL {
         toast("Pick a message first: open the menu on one of your messages and hit Add Attachments");
         return Outcome::None;
      }
      let target = target.unwrap();
      // same channel only or the files end up in some other chat
      if let Some(c) = place.channel {
         if c != target.channel {
            toast("Run /attach in the same channel as the message you picked");
            return Outcome::None;
         }
      }
      let mut files = vec![];
      for a in call.arguments {
         if let OptionValue::Attachment(f) = a.value {
            files.push(f);
         }
      }
      if files.is_empty() {
         toast("You didn't give it any files");
         return Outcome::None;
      }

      run(target, files).await;
      Outcome::None
   }
}
