// paste files and images into the edit box. discord's edit box only takes text so we grab
// ctrl+v ourselves when there's a file or picture on the clipboard and hand it to the plugin

use std::{
   ffi::c_void,
   sync::{
      Mutex,
      atomic::{
         AtomicBool,
         AtomicU32,
         AtomicU64,
         AtomicUsize,
         Ordering,
      },
   },
};

use windows_sys::Win32::{
   Foundation::{
      HWND,
      LPARAM,
      LRESULT,
      WPARAM,
   },
   System::{
      DataExchange::{
         CloseClipboard,
         GetClipboardData,
         IsClipboardFormatAvailable,
         OpenClipboard,
         RegisterClipboardFormatW,
      },
      Diagnostics::Debug::RtlLookupFunctionEntry,
      LibraryLoader::GetModuleHandleW,
      Memory::{
         GlobalLock,
         GlobalSize,
         GlobalUnlock,
      },
      Threading::GetCurrentThreadId,
   },
   UI::{
      Input::KeyboardAndMouse::{
         GetKeyState,
         VK_CONTROL,
         VK_INSERT,
         VK_SHIFT,
      },
      Shell::{
         DragQueryFileW,
         HDROP,
      },
      WindowsAndMessaging::{
         CallNextHookEx,
         HC_ACTION,
         MSG,
         PM_REMOVE,
         SetWindowsHookExW,
         WH_GETMESSAGE,
         WM_KEYDOWN,
         WM_NULL,
      },
   },
};

// just the front of sunbird's native api struct, we only need up to observe_draw
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Api {
   pub version:      u32,
   pub context:      usize,
   pub log:          unsafe extern "C" fn(usize, u32, *const u8, usize),
   pub hook:         unsafe extern "C" fn(usize, *mut c_void, *mut c_void, *mut *mut c_void) -> i32,
   pub unhook:       unsafe extern "C" fn(usize, *mut c_void) -> i32,
   pub query:        usize,
   pub observe_draw: unsafe extern "C" fn(usize, Option<unsafe extern "C" fn(usize, i32)>) -> i32,
}

const CF_DIB: u32 = 8;
const CF_HDROP: u32 = 15;
const CF_DIBV5: u32 = 17;

// same as the picker, sunbird and discord both cap files around here
const MAX: u64 = 25 << 20;

pub struct Pasted {
   pub name:  String,
   pub ctype: String,
   pub bytes: Vec<u8>,
}

// a copy, the pointer sunbird gives init is only good during init. a mutex not a OnceLock because
// sunbird keeps the dll loaded and runs init again on a reinstall, and that has to set up again
static API: Mutex<Option<Api>> = Mutex::new(None);
static PENDING: Mutex<Vec<Pasted>> = Mutex::new(Vec::new());
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static UI_THREAD: AtomicU32 = AtomicU32::new(0);
static KEY_HOOKED: AtomicBool = AtomicBool::new(false);
// the windows hook handle, so unload can take it off. without this every reinstall left an old
// copy still grabbing ctrl+v until discord restarted
static KEY_HOOK: AtomicUsize = AtomicUsize::new(0);
static UNLOADED: AtomicBool = AtomicBool::new(false);
// frame counters so we know if the edit box got drawn in the last frame
static FRAME: AtomicU64 = AtomicU64::new(0);
static EDIT_FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
static DEPTH: AtomicU32 = AtomicU32::new(0);

fn api() -> Option<Api> {
   *API.lock().unwrap_or_else(|e| e.into_inner())
}

// only for setup failures, so it's clear why the + or paste didn't turn on
pub fn log(text: &str) {
   if let Some(a) = api() {
      unsafe { (a.log)(a.context, 1, text.as_ptr(), text.len()) };
   }
}

pub fn editing() -> bool {
   let last = LAST_EDIT_MS.load(Ordering::Relaxed);
   EDIT_FRAME.load(Ordering::Relaxed) == FRAME.load(Ordering::Relaxed) || (last != 0 && now_ms().saturating_sub(last) < 1500)
}

static LAST_EDIT_MS: AtomicU64 = AtomicU64::new(0);

fn now_ms() -> u64 {
   unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() }
}

pub fn push(file: Pasted) {
   PENDING.lock().unwrap_or_else(|e| e.into_inner()).push(file);
}

// where discord's code section starts right now, sunbird's locators are saved against it
pub fn code_start() -> Option<usize> {
   let base = unsafe { GetModuleHandleW(std::ptr::null()) } as usize;
   let sections = unsafe { sections(base) }?;
   sections.iter().find(|s| s.0.starts_with(b".text")).map(|s| base + s.1)
}

pub fn take() -> Vec<Pasted> {
   std::mem::take(&mut *PENDING.lock().unwrap_or_else(|e| e.into_inner()))
}

// runs off the loader thread so scanning discord's 500mb exe doesn't freeze startup
pub fn start(api: *const Api) {
   if api.is_null() {
      return;
   }
   *API.lock().unwrap_or_else(|e| e.into_inner()) = Some(unsafe { *api });
   // fresh start, the last run's hooks came off when sunbird unloaded it
   UNLOADED.store(false, Ordering::Relaxed);
   KEY_HOOKED.store(false, Ordering::Relaxed);
   std::thread::spawn(|| {
      match unsafe { find_edit_box() } {
         Some(target) => unsafe { hook_edit_box(target) },
         None => log("couldn't find the edit box, paste and the + stay off"),
      }
   });
}

type Render = unsafe extern "C" fn(usize, usize, usize, usize, usize) -> usize;

// which message the open edit box is for. found by following the edit box's own state:
// the channel sits right in its props and the message is a couple pointers in
static EDIT_CHANNEL: AtomicU64 = AtomicU64::new(0);
// every discord-looking id we can reach from the edit box, most common first. the message being
// edited shows up way more than anything else, the plugin checks them against the api
static CANDIDATES: Mutex<Vec<u64>> = Mutex::new(Vec::new());
static WALKED_MS: AtomicU64 = AtomicU64::new(0);

pub fn target() -> (u64, Vec<u64>) {
   (EDIT_CHANNEL.load(Ordering::Relaxed), CANDIDATES.lock().unwrap_or_else(|e| e.into_inner()).clone())
}

// reads memory without crashing if a pointer is bad, windows just says no instead
fn peek(at: usize, len: usize) -> Option<Vec<u8>> {
   use windows_sys::Win32::System::{
      Diagnostics::Debug::ReadProcessMemory,
      Threading::GetCurrentProcess,
   };
   let mut buf = vec![0u8; len];
   let mut got = 0usize;
   let ok = unsafe { ReadProcessMemory(GetCurrentProcess(), at as *const c_void, buf.as_mut_ptr().cast(), len, &mut got) };
   (ok != 0 && got == len).then_some(buf)
}

fn read_u64(at: usize) -> Option<u64> {
   peek(at, 8).map(|b| u64::from_le_bytes(b.try_into().unwrap()))
}

fn snowflake(v: u64) -> bool {
   (1_000_000_000_000_000_000..2_000_000_000_000_000_000).contains(&v)
}

// props + 0x280 is the channel. the message moves around so walk the edit box's state for ids
fn remember(props: usize) {
   if let Some(c) = read_u64(props + 0x280).filter(|&v| snowflake(v)) {
      EDIT_CHANNEL.store(c, Ordering::Relaxed);
   }
   // the walk is a few thousand reads so only every half second
   if now_ms().saturating_sub(WALKED_MS.load(Ordering::Relaxed)) < 500 {
      return;
   }
   WALKED_MS.store(now_ms(), Ordering::Relaxed);
   let channel = EDIT_CHANNEL.load(Ordering::Relaxed);
   let mut counts: std::collections::HashMap<u64, u32> = std::collections::HashMap::new();
   let mut stack = vec![(props, 0u32)];
   let mut seen = std::collections::HashSet::new();
   while let Some((at, depth)) = stack.pop() {
      if !seen.insert(at) || seen.len() > 4000 {
         continue;
      }
      let len = if depth == 0 { 0x800 } else { 0x200 };
      let Some(bytes) = peek(at, len) else { continue };
      for o in (0..len).step_by(8) {
         let v = u64::from_le_bytes(bytes[o..o + 8].try_into().unwrap());
         if snowflake(v) {
            if v != channel {
               *counts.entry(v).or_default() += 1;
            }
         } else if depth < 3 && v > 0x10000 && v < 0x7fff_ffff_0000 && v % 8 == 0 {
            stack.push((v as usize, depth + 1));
         }
      }
   }
   let mut ranked: Vec<(u64, u32)> = counts.into_iter().collect();
   ranked.sort_by(|a, b| b.1.cmp(&a.1));
   *CANDIDATES.lock().unwrap_or_else(|e| e.into_inner()) = ranked.into_iter().take(400).map(|(v, _)| v).collect();
}

// gets called every time discord draws an edit box, we just note the frame and pass it on
unsafe extern "C" fn edit_box_detour(a: usize, b: usize, c: usize, d: usize, e: usize) -> usize {
   if b != 0 {
      remember(b);
   }
   EDIT_FRAME.store(FRAME.load(Ordering::Relaxed), Ordering::Relaxed);
   LAST_EDIT_MS.store(now_ms(), Ordering::Relaxed);
   // first draw tells us which thread is discord's ui thread, that's where the key hook goes
   if !KEY_HOOKED.swap(true, Ordering::Relaxed) {
      let thread = unsafe { GetCurrentThreadId() };
      UI_THREAD.store(thread, Ordering::Relaxed);
      let me = our_module();
      let hook = unsafe { SetWindowsHookExW(WH_GETMESSAGE, Some(on_message), me, thread) };
      if hook.is_null() {
         log("couldn't hook ctrl+v, paste stays off");
      } else {
         KEY_HOOK.store(hook as usize, Ordering::Relaxed);
      }
   }
   let original: Render = unsafe { std::mem::transmute(ORIGINAL.load(Ordering::Relaxed)) };
   unsafe { original(a, b, c, d, e) }
}

// a draw can happen inside another one so only the outermost counts as a frame
unsafe extern "C" fn on_draw(_renderer: usize, entering: i32) {
   if entering != 0 {
      if DEPTH.fetch_add(1, Ordering::Relaxed) == 0 {
         FRAME.fetch_add(1, Ordering::Relaxed);
      }
   } else {
      let _ = DEPTH.try_update(Ordering::Relaxed, Ordering::Relaxed, |d| d.checked_sub(1));
   }
}

fn our_module() -> windows_sys::Win32::Foundation::HINSTANCE {
   use windows_sys::Win32::System::LibraryLoader::{
      GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
      GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
      GetModuleHandleExW,
   };
   let mut module = std::ptr::null_mut();
   unsafe {
      GetModuleHandleExW(
         GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
         our_module as *const u16,
         &mut module,
      )
   };
   module
}

unsafe fn hook_edit_box(target: usize) {
   let Some(a) = api() else { return };
   let mut original: *mut c_void = std::ptr::null_mut();
   let ok = unsafe { (a.hook)(a.context, target as *mut c_void, edit_box_detour as *mut c_void, &mut original) };
   if ok != 0 || original.is_null() {
      log(&format!("hooking the edit box failed ({ok}), paste and the + stay off"));
      return;
   }
   ORIGINAL.store(original as usize, Ordering::Relaxed);
   unsafe { (a.observe_draw)(a.context, Some(on_draw)) };
   crate::plus::start(&a, target);
}

// finds the edit box by the "edit-emoji-tooltip" text it uses instead of a fixed address,
// so a discord update that moves stuff around doesn't break it right away
unsafe fn find_edit_box() -> Option<usize> {
   let base = unsafe { GetModuleHandleW(std::ptr::null()) } as usize;
   let sections = unsafe { sections(base) }?;
   let needle = b"edit-emoji-tooltip";
   let mut text_at = None;
   for &(name, start, len) in &sections {
      if name.starts_with(b".text") {
         continue;
      }
      let bytes = unsafe { std::slice::from_raw_parts((base + start) as *const u8, len) };
      if let Some(i) = bytes.windows(needle.len()).position(|w| w == needle) {
         text_at = Some(base + start + i);
         break;
      }
   }
   let text_at = text_at?;
   let &(_, start, len) = sections.iter().find(|s| s.0.starts_with(b".text"))?;
   let code = unsafe { std::slice::from_raw_parts((base + start) as *const u8, len) };
   // lea reg,[rip+disp32] is 48/4c 8d then a modrm with rip addressing
   for i in 0..code.len().saturating_sub(7) {
      if (code[i] == 0x48 || code[i] == 0x4c) && code[i + 1] == 0x8d && code[i + 2] & 0xc7 == 0x05 {
         let disp = i32::from_le_bytes([code[i + 3], code[i + 4], code[i + 5], code[i + 6]]);
         let next = base + start + i + 7;
         if next.wrapping_add(disp as isize as usize) == text_at {
            return unsafe { function_start(base + start + i) };
         }
      }
   }
   None
}

// the pe's section table as (name, rva, size)
unsafe fn sections(base: usize) -> Option<Vec<([u8; 8], usize, usize)>> {
   let read32 = |at: usize| unsafe { (at as *const u32).read_unaligned() } as usize;
   let read16 = |at: usize| unsafe { (at as *const u16).read_unaligned() } as usize;
   let nt = base + read32(base + 0x3c);
   let count = read16(nt + 6);
   let optional = read16(nt + 20);
   let first = nt + 24 + optional;
   let mut out = Vec::new();
   for n in 0..count {
      let s = first + n * 40;
      let mut name = [0u8; 8];
      name.copy_from_slice(unsafe { std::slice::from_raw_parts(s as *const u8, 8) });
      out.push((name, read32(s + 12), read32(s + 8)));
   }
   Some(out)
}

// rust splits big functions into chunks, so follow the unwind chain back to the real start
unsafe fn function_start(addr: usize) -> Option<usize> {
   let mut image = 0u64;
   let mut entry = unsafe { RtlLookupFunctionEntry(addr as u64, &mut image, std::ptr::null_mut()) };
   if entry.is_null() {
      return None;
   }
   loop {
      let f = unsafe { &*entry };
      let info = image as usize + unsafe { f.Anonymous.UnwindData } as usize;
      let flags = unsafe { *(info as *const u8) } >> 3;
      if flags & 4 == 0 {
         return Some(image as usize + f.BeginAddress as usize);
      }
      let codes = unsafe { *((info + 2) as *const u8) } as usize;
      entry = (info + 4 + ((codes + 1) & !1) * 2) as *mut _;
   }
}

// sees every message discord's ui thread pulls, we only care about ctrl+v and shift+insert
unsafe extern "system" fn on_message(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
   if !UNLOADED.load(Ordering::Relaxed) && code == HC_ACTION as i32 && wparam == PM_REMOVE as usize && lparam != 0 {
      let msg = unsafe { &mut *(lparam as *mut MSG) };
      if msg.message == WM_KEYDOWN && pasting(msg.wParam) && editing() {
         let files = unsafe { read_clipboard(msg.hwnd) };
         if !files.is_empty() {
            PENDING.lock().unwrap_or_else(|e| e.into_inner()).extend(files);
            // eat the key so discord doesn't also try to paste
            msg.message = WM_NULL;
         }
      }
   }
   unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) }
}

fn pasting(key: WPARAM) -> bool {
   let down = |k: u16| unsafe { GetKeyState(k as i32) } < 0;
   (key == b'V' as usize && down(VK_CONTROL)) || (key == VK_INSERT as usize && down(VK_SHIFT))
}

// files first, then a png someone copied, then a raw bitmap like the snipping tool gives you
unsafe fn read_clipboard(owner: HWND) -> Vec<Pasted> {
   let png_format = unsafe { RegisterClipboardFormatW(windows_sys::w!("PNG")) };
   let any = unsafe {
      IsClipboardFormatAvailable(CF_HDROP) != 0
         || IsClipboardFormatAvailable(png_format) != 0
         || IsClipboardFormatAvailable(CF_DIBV5) != 0
         || IsClipboardFormatAvailable(CF_DIB) != 0
   };
   if !any || unsafe { OpenClipboard(owner) } == 0 {
      return Vec::new();
   }
   let mut out = Vec::new();
   unsafe {
      if IsClipboardFormatAvailable(CF_HDROP) != 0 {
         out = files(GetClipboardData(CF_HDROP) as HDROP);
      } else if let Some(bytes) = global(GetClipboardData(png_format)) {
         out.push(Pasted { name: "image.png".into(), ctype: "image/png".into(), bytes });
      } else if let Some(dib) = global(GetClipboardData(CF_DIBV5)).or_else(|| global(GetClipboardData(CF_DIB))) {
         if let Some(bytes) = dib_to_png(&dib) {
            out.push(Pasted { name: "image.png".into(), ctype: "image/png".into(), bytes });
         }
      }
      CloseClipboard();
   }
   out
}

unsafe fn global(handle: *mut c_void) -> Option<Vec<u8>> {
   if handle.is_null() {
      return None;
   }
   let size = unsafe { GlobalSize(handle) };
   let ptr = unsafe { GlobalLock(handle) } as *const u8;
   if ptr.is_null() || size == 0 {
      return None;
   }
   let bytes = unsafe { std::slice::from_raw_parts(ptr, size) }.to_vec();
   unsafe { GlobalUnlock(handle) };
   Some(bytes)
}

unsafe fn files(drop: HDROP) -> Vec<Pasted> {
   let mut out = Vec::new();
   if drop.is_null() {
      return out;
   }
   let count = unsafe { DragQueryFileW(drop, u32::MAX, std::ptr::null_mut(), 0) };
   // discord's limit is 10 per message anyway
   for i in 0..count.min(10) {
      let len = unsafe { DragQueryFileW(drop, i, std::ptr::null_mut(), 0) } as usize;
      let mut buf = vec![0u16; len + 1];
      unsafe { DragQueryFileW(drop, i, buf.as_mut_ptr(), buf.len() as u32) };
      let path = std::path::PathBuf::from(String::from_utf16_lossy(&buf[..len]));
      if !std::fs::metadata(&path).map(|m| m.is_file() && m.len() <= MAX).unwrap_or(false) {
         continue;
      }
      let Ok(bytes) = std::fs::read(&path) else { continue };
      let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
      out.push(Pasted { ctype: String::new(), name, bytes });
   }
   out
}

// windows screenshots come as a dib, which is a bmp without the file header. turn it into a png
fn dib_to_png(dib: &[u8]) -> Option<Vec<u8>> {
   let u32_at = |o: usize| dib.get(o..o + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
   let header = u32_at(0)? as usize;
   let width = u32_at(4)? as i32;
   let height = u32_at(8)? as i32;
   let bits = u16::from_le_bytes([*dib.get(14)?, *dib.get(15)?]);
   let compression = u32_at(16)?;
   let colors = u32_at(32).unwrap_or(0) as usize;
   if width <= 0 || height == 0 || !(bits == 24 || bits == 32) {
      return None;
   }
   // bitfields on a plain header puts 3 masks after it, v4/v5 headers carry them inside
   let mut offset = header + colors * 4;
   if compression == 3 && header == 40 {
      offset += 12;
   }
   let (w, h) = (width as usize, height.unsigned_abs() as usize);
   let bottom_up = height > 0;
   let stride = (w * bits as usize / 8 + 3) & !3;
   let pixels = dib.get(offset..offset + stride * h)?;
   let mut rgba = vec![0u8; w * h * 4];
   let mut any_alpha = false;
   for y in 0..h {
      let row = &pixels[(if bottom_up { h - 1 - y } else { y }) * stride..];
      for x in 0..w {
         let (src, dst) = (x * bits as usize / 8, (y * w + x) * 4);
         rgba[dst] = row[src + 2];
         rgba[dst + 1] = row[src + 1];
         rgba[dst + 2] = row[src];
         rgba[dst + 3] = if bits == 32 { row[src + 3] } else { 255 };
         any_alpha |= bits == 32 && row[src + 3] != 0;
      }
   }
   // lots of apps leave alpha at 0 on 32 bit bitmaps which would make the whole thing invisible
   if !any_alpha {
      for px in rgba.chunks_exact_mut(4) {
         px[3] = 255;
      }
   }
   let mut out = Vec::new();
   let mut png = png::Encoder::new(&mut out, w as u32, h as u32);
   png.set_color(png::ColorType::Rgba);
   png.set_depth(png::BitDepth::Eight);
   png.set_compression(png::Compression::Fast);
   png.write_header().ok()?.write_image_data(&rgba).ok()?;
   Some(out)
}

// sunbird took our edit box hook off already, this takes the ctrl+v one off too
pub fn unload() {
   UNLOADED.store(true, Ordering::Relaxed);
   KEY_HOOKED.store(false, Ordering::Relaxed);
   let hook = KEY_HOOK.swap(0, Ordering::Relaxed);
   if hook != 0 {
      unsafe { windows_sys::Win32::UI::WindowsAndMessaging::UnhookWindowsHookEx(hook as _) };
   }
}
