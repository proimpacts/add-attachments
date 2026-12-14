// tiny native lib so the plugin can open the real file picker, sunbird doesn't give plugins one
// reply is the file name, a zero byte, then the file bytes. empty reply means you hit cancel

use std::{
   ffi::c_void,
   path::PathBuf,
};

type Reply = unsafe extern "C" fn(slot: *mut c_void, bytes: *const u8, len: usize);

// same cap sunbird uses for /attach files
const MAX: u64 = 25 << 20;

#[cfg(windows)]
mod paste;
#[cfg(windows)]
mod plus;

// the + in the edit box opens the same picker, and the file joins whatever got pasted
#[cfg(windows)]
pub(crate) fn pick_pasted() -> Option<paste::Pasted> {
   let path = pick()?;
   let meta = std::fs::metadata(&path).ok()?;
   if !meta.is_file() || meta.len() > MAX {
      return None;
   }
   let bytes = std::fs::read(&path).ok()?;
   let name = path.file_name()?.to_string_lossy().into_owned();
   Some(paste::Pasted { name, ctype: String::new(), bytes })
}

#[unsafe(no_mangle)]
pub extern "C" fn sunbird_native_init(api: *const c_void) -> i32 {
   // paste only works on windows for now, the rest just get the picker
   #[cfg(windows)]
   paste::start(api.cast());
   #[cfg(not(windows))]
   let _ = api;
   0
}

#[unsafe(no_mangle)]
pub extern "C" fn sunbird_native_unload() {
   #[cfg(windows)]
   paste::unload();
}

// what the plugin polls: 1 byte for whether an edit box is open, the channel as a u64, a u16
// count of candidate message ids and those u64s, a u32 count, then for each
// file its name, content type and bytes, each with a u32 length in front
#[unsafe(no_mangle)]
pub unsafe extern "C" fn take_paste(_arg: *const u8, _len: usize, reply: Reply, slot: *mut c_void) {
   let mut out = Vec::new();
   #[cfg(windows)]
   {
      out.push(paste::editing() as u8);
      let (channel, ids) = paste::target();
      out.extend(channel.to_le_bytes());
      out.extend((ids.len() as u16).to_le_bytes());
      for id in ids {
         out.extend(id.to_le_bytes());
      }
      let files = paste::take();
      out.extend((files.len() as u32).to_le_bytes());
      for f in files {
         for part in [f.name.as_bytes(), f.ctype.as_bytes(), &f.bytes] {
            out.extend((part.len() as u32).to_le_bytes());
            out.extend_from_slice(part);
         }
      }
   }
   #[cfg(not(windows))]
   out.extend([0u8; 15]);
   unsafe { reply(slot, out.as_ptr(), out.len()) };
}

#[cfg(windows)]
fn pick() -> Option<PathBuf> {
   use std::os::windows::ffi::OsStringExt;

   use windows_sys::Win32::{
      System::Com::{
         COINIT_APARTMENTTHREADED,
         CoInitializeEx,
         CoUninitialize,
      },
      UI::{
         Controls::Dialogs::{
            GetOpenFileNameW,
            OFN_EXPLORER,
            OFN_FILEMUSTEXIST,
            OFN_NOCHANGEDIR,
            OFN_PATHMUSTEXIST,
            OPENFILENAMEW,
         },
         WindowsAndMessaging::GetForegroundWindow,
      },
   };

   // the dialog wants its own single threaded com thread or shell extensions freak out
   std::thread::spawn(|| unsafe {
      CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32);
      let mut buf = vec![0u16; 32768];
      let mut ofn: OPENFILENAMEW = std::mem::zeroed();
      ofn.lStructSize = size_of::<OPENFILENAMEW>() as u32;
      // owned by discord so it pops up on top instead of hiding behind it
      ofn.hwndOwner = GetForegroundWindow();
      ofn.lpstrFile = buf.as_mut_ptr();
      ofn.nMaxFile = buf.len() as u32;
      ofn.Flags = OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR;
      let ok = GetOpenFileNameW(&mut ofn) != 0;
      CoUninitialize();
      if !ok {
         return None;
      }
      let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
      Some(PathBuf::from(std::ffi::OsString::from_wide(&buf[..end])))
   })
   .join()
   .ok()
   .flatten()
}

// runs a picker program and takes the path it prints. any fail or cancel is just None
#[cfg(unix)]
fn ask(program: &str, args: &[&str]) -> Option<Option<PathBuf>> {
   let out = std::process::Command::new(program).args(args).output().ok()?;
   // it ran, so a bad exit code means you cancelled, don't try the next picker
   if !out.status.success() {
      return Some(None);
   }
   let path = String::from_utf8_lossy(&out.stdout).trim_end_matches(['\n', '\r']).to_string();
   if path.is_empty() {
      return Some(None);
   }
   Some(Some(PathBuf::from(path)))
}

// finder's own picker thru applescript so we don't have to link all of cocoa for one dialog
#[cfg(target_os = "macos")]
fn pick() -> Option<PathBuf> {
   ask("osascript", &[
      "-e",
      "tell application (path to frontmost application as text) to POSIX path of (choose file with prompt \"Add Attachment\")",
   ])
   .flatten()
}

// linux has no one picker so try whatever the desktop ships, gnome then kde then the rest
#[cfg(all(unix, not(target_os = "macos")))]
fn pick() -> Option<PathBuf> {
   NO_PICKER.store(false, std::sync::atomic::Ordering::Relaxed);
   let tries: [(&str, &[&str]); 4] = [
      ("zenity", &["--file-selection", "--title=Add Attachment"]),
      ("kdialog", &["--getopenfilename", ".", "--title", "Add Attachment"]),
      ("yad", &["--file", "--title=Add Attachment"]),
      ("qarma", &["--file-selection", "--title=Add Attachment"]),
   ];
   for (program, args) in tries {
      // None here means the program isn't installed so keep going
      if let Some(picked) = ask(program, args) {
         return picked;
      }
   }
   // none of them are installed, tell the plugin so it can fall back to /attach
   NO_PICKER.store(true, std::sync::atomic::Ordering::Relaxed);
   None
}

#[cfg(all(unix, not(target_os = "macos")))]
static NO_PICKER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn no_picker() -> bool {
   #[cfg(all(unix, not(target_os = "macos")))]
   return NO_PICKER.load(std::sync::atomic::Ordering::Relaxed);
   #[cfg(not(all(unix, not(target_os = "macos"))))]
   false
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn pick_file(_arg: *const u8, _len: usize, reply: Reply, slot: *mut c_void) {
   let Some(path) = pick() else {
      // a lone 1 byte means there's no picker at all, empty means you cancelled
      if no_picker() {
         unsafe { reply(slot, [1u8].as_ptr(), 1) };
      }
      return;
   };
   let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
   let mut out = name.into_bytes();
   out.push(0);
   // too big just sends the name back with no bytes and the plugin yells about it
   if std::fs::metadata(&path).map(|m| m.len() <= MAX).unwrap_or(false) {
      if let Ok(bytes) = std::fs::read(&path) {
         out.extend(bytes);
      }
   }
   unsafe { reply(slot, out.as_ptr(), out.len()) };
}
