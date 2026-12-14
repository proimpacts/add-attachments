// the + right before the emoji button in the edit box, like vencord's. discord builds that spot
// as a div named "edit-emoji-tooltip", so we hook the call that names divs and when it's that one
// we drop our own + into it before discord adds the emoji. clicking it opens the file picker and
// the file goes thru the same path as a paste.
//
// building gpui stuff from outside is all raw calls into discord, so the addresses come from
// sunbird's own locators.json instead of us hunting for them again. same trick sunbird uses for
// its buttons in the main message box (crates/runtime-desktop/src/composer.rs, EUPL-1.2)

use std::{
   ffi::c_void,
   sync::{
      OnceLock,
      atomic::{
         AtomicUsize,
         Ordering,
      },
   },
};

use crate::paste::{
   self,
   Api,
   log,
};

// what we need out of locators.json, already moved to where discord loaded this time
#[derive(Clone, Copy)]
struct Gpui {
   caller_loc:     usize,
   div_new:        usize,
   div_flex:       usize,
   div_style_mut:  usize,
   div_push_any:   usize,
   svg_new:        usize,
   svg_path:       usize,
   svg_into_any:   usize,
   svg_style_box:  usize,
   listener_push:  usize,
   is_hovered:     usize,
   mouse_down:     usize,
   interactivity:  usize,
   children:       usize,
   align_items:    usize,
   mouse_cursor:   usize,
   size:           [usize; 2],
   flex_shrink:    usize,
   text_color:     usize,
   style_bytes:    usize,
   div_into_any:   usize,
   position:       usize,
   inset:          [usize; 4],
   padding:        [usize; 4],
   // for the grey box behind the + on hover, like the emoji button has
   hover:          Option<Hover>,
   corner_radii:   [usize; 4],
   background:     usize,
   str_into_any:   usize,
   opacity:        usize,
   font_size:      usize,
   line_height:    usize,
   margin:         [usize; 4],
   white_space:    usize,
   justify:        usize,
   font_weight:    usize,
}

#[derive(Clone, Copy)]
struct Hover {
   slot:  usize,
   alloc: usize,
   div_id: usize,
}

static GPUI: OnceLock<Gpui> = OnceLock::new();
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

#[repr(C, align(16))]
struct Buf<const N: usize>([u8; N]);

impl<const N: usize> Buf<N> {
   fn new() -> Self {
      Self([0; N])
   }
   fn ptr(&mut self) -> *mut u8 {
      self.0.as_mut_ptr()
   }
}

// same sizes sunbird uses, a div fits in 0x100 and an svg in 0x800
type Div = Buf<0x100>;
type Svg = Buf<0x800>;
type AnyElement = Buf<0x20>;

// a closure gpui calls on mouse down. zero sized so gpui never reads or frees the data pointer
#[repr(C)]
struct FnVtbl {
   drop_in_place: *const c_void,
   size:          usize,
   align:         usize,
   call_once:     *const c_void,
   call_mut:      *const c_void,
   call:          *const c_void,
   extra:         *const c_void,
}
unsafe impl Sync for FnVtbl {}

static PRESS: FnVtbl = FnVtbl {
   drop_in_place: noop as *const c_void,
   size:          0,
   align:         1,
   call_once:     pressed as *const c_void,
   call_mut:      pressed as *const c_void,
   call:          pressed as *const c_void,
   extra:         std::ptr::null(),
};

unsafe extern "C" fn noop(_: *mut u8) {}

// gpui hands mouse down listeners the event phase and the hitbox, we only care about a real
// click on our own + so it doesn't fire when you click somewhere else in the window
unsafe fn pressed(_data: *const u8, _event: *mut u8, phase: u8, hitbox: *const c_void, window: *const c_void, _app: *mut u8) {
   let _ = std::panic::catch_unwind(|| {
      let Some(g) = GPUI.get() else { return };
      let hovered: unsafe extern "C" fn(*const c_void, *const c_void) -> bool = unsafe { std::mem::transmute(g.is_hovered) };
      if phase == 0 && unsafe { hovered(hitbox, window) } {
         // never block discord's ui thread on a file dialog
         std::thread::spawn(|| {
            if let Some(file) = crate::pick_pasted() {
               paste::push(file);
            }
         });
      }
   });
}

pub fn start(api: &Api, edit_box: usize) {
   let Some(g) = load_locators(api) else {
      log("no sunbird locators for this discord build, the + stays off");
      return;
   };
   let _ = GPUI.set(g);
   let Some(target) = (unsafe { name_call(edit_box) }) else {
      log("couldn't find the edit box's emoji spot, the + stays off");
      return;
   };
   let mut original: *mut c_void = std::ptr::null_mut();
   let ok = unsafe { (api.hook)(api.context, target as *mut c_void, named as *mut c_void, &mut original) };
   if ok != 0 || original.is_null() {
      log(&format!("hooking the div namer failed ({ok}), the + stays off"));
      return;
   }
   ORIGINAL.store(original as usize, Ordering::Relaxed);
}

// right after the edit box loads "edit-emoji-tooltip" it calls the div namer with it,
// so follow the first call after that lea
unsafe fn name_call(edit_box: usize) -> Option<usize> {
   let needle = b"edit-emoji-tooltip";
   let code = unsafe { std::slice::from_raw_parts(edit_box as *const u8, 0x1000) };
   for i in 0..code.len() - 7 {
      if (code[i] == 0x48 || code[i] == 0x4c) && code[i + 1] == 0x8d && code[i + 2] & 0xc7 == 0x05 {
         let disp = i32::from_le_bytes(code[i + 3..i + 7].try_into().ok()?);
         let at = (edit_box + i + 7).wrapping_add(disp as isize as usize);
         if unsafe { std::slice::from_raw_parts(at as *const u8, needle.len()) } != needle {
            continue;
         }
         for j in i + 7..(i + 80).min(code.len() - 5) {
            if code[j] == 0xe8 {
               let rel = i32::from_le_bytes(code[j + 1..j + 5].try_into().ok()?);
               return Some((edit_box + j + 5).wrapping_add(rel as isize as usize));
            }
         }
      }
   }
   None
}

type NameFn = unsafe extern "C" fn(*mut u8, *mut u8, *const usize) -> *mut u8;

// discord's div.id(name). runs for every named div so bail fast unless it's the emoji spot
unsafe extern "C" fn named(out: *mut u8, div: *mut u8, id: *const usize) -> *mut u8 {
   let original: NameFn = unsafe { std::mem::transmute(ORIGINAL.load(Ordering::Relaxed)) };
   let mine = !id.is_null() && unsafe { is_emoji_spot(id) };
   let ret = unsafe { original(out, div, id) };
   if mine && !out.is_null() {
      let _ = std::panic::catch_unwind(|| unsafe { add_plus(out) });
   }
   ret
}

unsafe fn is_emoji_spot(id: *const usize) -> bool {
   let (ptr, len) = unsafe { (*id, *id.add(1)) };
   let want = b"edit-emoji-tooltip";
   len == want.len() && ptr != 0 && unsafe { std::slice::from_raw_parts(ptr as *const u8, len) } == want
}

unsafe fn add_plus(wrapper: *mut u8) {
   let Some(g) = GPUI.get() else { return };
   unsafe {
      let div_new: unsafe extern "C" fn(*mut u8, usize) -> *mut u8 = std::mem::transmute(g.div_new);
      let div_flex: unsafe extern "C" fn(*mut u8, *mut u8) -> *mut u8 = std::mem::transmute(g.div_flex);
      let style_mut: unsafe extern "C" fn(*mut u8) -> *mut u8 = std::mem::transmute(g.div_style_mut);
      let push_any: unsafe extern "C" fn(*mut u8, *mut u8) = std::mem::transmute(g.div_push_any);
      let svg_new: unsafe extern "C" fn(*mut u8, usize) -> *mut u8 = std::mem::transmute(g.svg_new);
      let svg_path: unsafe extern "C" fn(*mut u8, *mut u8, *const u8, usize) -> *mut u8 = std::mem::transmute(g.svg_path);
      let svg_any: unsafe extern "C" fn(*mut u8, *mut u8) -> *mut u8 = std::mem::transmute(g.svg_into_any);
      let listen: unsafe extern "C" fn(*mut u8, *mut u8, *const FnVtbl) = std::mem::transmute(g.listener_push);

      // the + itself, a little flex box with discord's own CirclePlus icon in it
      let mut fresh = Div::new();
      div_new(fresh.ptr(), g.caller_loc);
      // a blank style to copy for the hover one, grabbed before we touch anything
      let blank_style = {
         let p = style_mut(fresh.ptr());
         (!p.is_null()).then(|| std::slice::from_raw_parts(p, g.style_bytes).to_vec())
      };
      let mut cell = Div::new();
      div_flex(cell.ptr(), fresh.ptr());
      style(g, style_mut(cell.ptr()), |s| {
         s.byte(g.mouse_cursor, 5);
         s.byte(g.align_items, 4);
      });
      let mut blank = Svg::new();
      let mut icon = Svg::new();
      let path = "icons/CirclePlus.svg";
      svg_new(blank.ptr(), g.caller_loc);
      svg_path(icon.ptr(), blank.ptr(), path.as_ptr(), path.len());
      let icon_style = icon.ptr().add(g.svg_style_box).cast::<*mut u8>().read_unaligned();
      style(g, icon_style, |s| {
         s.len(g.size[0], rems(1.25));
         s.len(g.size[1], rems(1.25));
         s.float(g.flex_shrink, 0.0);
         // the same soft grey discord's chat bar icons use
         s.hsla(g.text_color, [0.63, 0.05, 0.72, 1.0]);
      });
      let mut any = AnyElement::new();
      svg_any(any.ptr(), icon.ptr());
      push_any(cell.ptr().add(g.children), any.ptr());

      let interactivity = cell.ptr().add(g.interactivity).cast::<*mut u8>().read_unaligned();
      if !interactivity.is_null() {
         listen(interactivity.add(g.mouse_down), 1 as *mut u8, &PRESS);
      }

      // into an AnyElement so it can go inside the tooltip wrapper
      let mut cell_any = AnyElement::new();
      let div_any: unsafe extern "C" fn(*mut u8, *mut u8) -> *mut u8 = std::mem::transmute(g.div_into_any);
      div_any(cell_any.ptr(), cell.ptr());

      // the + floats just left of the emoji spot instead of sitting inside it, otherwise the
      // spot gets wider and discord centers "Select emoji" over both buttons
      let float = |div: *mut u8| {
         style(g, style_mut(div), |s| {
            s.byte(g.position, 1);
            s.len(g.inset[0], 0);
            s.len(g.inset[2], 0);
            s.len(g.inset[1], fraction(1.0));
            s.len(g.padding[1], rems(0.5));
            s.byte(g.align_items, 4);
         });
      };

      let mut inside = AnyElement::new();
      std::ptr::copy_nonoverlapping(cell_any.ptr(), inside.ptr(), 0x20);
      // the grey box on hover sits outside discord's tooltip, our own id and hover style inside it
      // is what kept "Add Attachments" from showing
      let mut box_blank = Div::new();
      div_new(box_blank.ptr(), g.caller_loc);
      let mut boxed = Div::new();
      div_flex(boxed.ptr(), box_blank.ptr());
      // gpui only tracks hover on divs with an id
      if let Some(h) = g.hover {
         let div_id: unsafe extern "C" fn(*mut u8, *mut u8, *const u8, usize) -> *mut u8 = std::mem::transmute(h.div_id);
         let id = "add-attachments-plus-box";
         let mut named = Div::new();
         div_id(named.ptr(), boxed.ptr(), id.as_ptr(), id.len());
         boxed = named;
      }
      style(g, style_mut(boxed.ptr()), |s| {
         s.byte(g.align_items, 4);
         // same rounded box size as the emoji button so the hover looks the same
         for &c in &g.corner_radii {
            s.len(c, rems(0.375));
         }
         for &pd in &g.padding {
            s.len(pd, rems(0.25));
         }
      });
      if let (Some(h), Some(blank)) = (g.hover, blank_style.as_ref()) {
         let inter = boxed.ptr().add(g.interactivity).cast::<*mut u8>().read_unaligned();
         if !inter.is_null() {
            let slot = inter.add(h.slot).cast::<*mut u8>();
            if slot.read_unaligned().is_null() {
               let alloc: unsafe extern "C" fn(usize, usize) -> *mut u8 = std::mem::transmute(h.alloc);
               let hover = alloc(8, g.style_bytes);
               if !hover.is_null() {
                  std::ptr::copy_nonoverlapping(blank.as_ptr(), hover, blank.len());
                  let s = Style { ptr: hover, bytes: g.style_bytes };
                  // a solid background is tag 0 then the color, gradient stops zeroed
                  if g.background + 0x48 <= g.style_bytes {
                     s.put(g.background, 0u64);
                     s.put(g.background + 8, [0.0f32, 0.0, 1.0, 0.08]);
                     s.put(g.background + 0x18, [0u64; 6]);
                  }
                  slot.write_unaligned(hover);
               }
            }
         }
      }
      push_any(boxed.ptr().add(g.children), inside.ptr());
      if let Some(mut tip) = tooltip(g, blank_style.as_deref()) {
         push_any(boxed.ptr().add(g.children), tip.ptr());
      }
      let mut boxed_any = AnyElement::new();
      div_any(boxed_any.ptr(), boxed.ptr());
      // our own holder does the floating: flex so the + sits centered next to the emoji instead
      // of hugging the top, and outside the emoji spot so "Select emoji" stays centered
      let mut blank = Div::new();
      div_new(blank.ptr(), g.caller_loc);
      let mut holder = Div::new();
      div_flex(holder.ptr(), blank.ptr());
      float(holder.ptr());
      push_any(holder.ptr().add(g.children), boxed_any.ptr());
      let mut out = AnyElement::new();
      div_any(out.ptr(), holder.ptr());
      // straight into the emoji spot's children, the spot itself stays exactly how discord made it
      push_any(wrapper.add(g.children), out.ptr());
   }
}

// gives a div an id and a hover style, gpui only tracks hover on divs with an id
unsafe fn on_hover(g: &Gpui, div: &mut Div, id: &'static str, blank: Option<&[u8]>, f: impl FnOnce(&Style)) {
   let (Some(h), Some(blank)) = (g.hover, blank) else { return };
   unsafe {
      let div_id: unsafe extern "C" fn(*mut u8, *mut u8, *const u8, usize) -> *mut u8 = std::mem::transmute(h.div_id);
      let mut named = Div::new();
      div_id(named.ptr(), div.ptr(), id.as_ptr(), id.len());
      *div = named;
      let inter = div.ptr().add(g.interactivity).cast::<*mut u8>().read_unaligned();
      if inter.is_null() {
         return;
      }
      let slot = inter.add(h.slot).cast::<*mut u8>();
      if !slot.read_unaligned().is_null() {
         return;
      }
      let alloc: unsafe extern "C" fn(usize, usize) -> *mut u8 = std::mem::transmute(h.alloc);
      let hover = alloc(8, g.style_bytes);
      if hover.is_null() {
         return;
      }
      std::ptr::copy_nonoverlapping(blank.as_ptr(), hover, blank.len().min(g.style_bytes));
      f(&Style { ptr: hover, bytes: g.style_bytes });
      slot.write_unaligned(hover);
   }
}

// "Add Attachments" above the +. discord's own tooltip stuff wouldn't show inside the edit box,
// so this is a little bubble of our own that's see-through until you hover. it hangs over the
// + so hovering the + is hovering it, and fades in with the same hover styles the grey box uses
unsafe fn tooltip(g: &Gpui, blank: Option<&[u8]>) -> Option<AnyElement> {
   g.hover?;
   unsafe {
      let div_new: unsafe extern "C" fn(*mut u8, usize) -> *mut u8 = std::mem::transmute(g.div_new);
      let div_flex: unsafe extern "C" fn(*mut u8, *mut u8) -> *mut u8 = std::mem::transmute(g.div_flex);
      let style_mut: unsafe extern "C" fn(*mut u8) -> *mut u8 = std::mem::transmute(g.div_style_mut);
      let push_any: unsafe extern "C" fn(*mut u8, *mut u8) = std::mem::transmute(g.div_push_any);
      let div_any: unsafe extern "C" fn(*mut u8, *mut u8) -> *mut u8 = std::mem::transmute(g.div_into_any);
      let str_any: unsafe extern "C" fn(*mut u8, *mut SharedString) -> *mut u8 = std::mem::transmute(g.str_into_any);
      let fresh = |make: unsafe extern "C" fn(*mut u8, *mut u8) -> *mut u8| {
         let mut b = Div::new();
         div_new(b.ptr(), g.caller_loc);
         let mut d = Div::new();
         make(d.ptr(), b.ptr());
         d
      };

      // the dark bubble with the text, same look as discord's tooltips
      let mut bubble = fresh(div_flex);
      style(g, style_mut(bubble.ptr()), |s| {
         s.byte(g.align_items, 4);
         for &c in &g.corner_radii {
            s.len(c, rems(0.375));
         }
         s.len(g.padding[0], rems(0.5));
         s.len(g.padding[2], rems(0.5));
         s.len(g.padding[1], rems(0.75));
         s.len(g.padding[3], rems(0.75));
         s.len(g.font_size, rems(0.875));
         s.len(g.line_height, rems(1.125));
         // one line, the column it sits in is only as wide as the +
         s.byte(g.white_space, 1);
         s.float(g.flex_shrink, 0.0);
         s.hsla(g.text_color, [0.0, 0.0, 0.95, 1.0]);
         // a bit heavier like discord's own tooltip text
         s.float(g.font_weight, 500.0);
         if g.background + 0x48 <= g.style_bytes {
            s.put(g.background, 0u64);
            s.put(g.background + 8, [0.63f32, 0.08, 0.075, 1.0]);
            s.put(g.background + 0x18, [0u64; 6]);
         }
      });
      let mut label = SharedString::fixed("Add Attachments");
      let mut text = AnyElement::new();
      str_any(text.ptr(), &mut label);
      push_any(bubble.ptr().add(g.children), text.ptr());

      // centered over the + like "Select emoji" is over the emoji: a zero width anchor sits at the
      // middle of the + and the bubble centers itself on it, whatever width the text ends up
      let mut anchor = fresh(div_flex);
      style(g, style_mut(anchor.ptr()), |s| {
         s.byte(g.position, 1);
         s.len(g.inset[3], fraction(0.5));
         s.len(g.inset[2], fraction(1.0));
         s.len(g.margin[2], rems(0.5));
         s.len(g.size[0], 0);
         s.byte(g.justify, 4);
         s.byte(g.align_items, 4);
      });
      let mut b_any = AnyElement::new();
      div_any(b_any.ptr(), bubble.ptr());
      push_any(anchor.ptr().add(g.children), b_any.ptr());

      // an invisible box exactly over the +, hovering it is what shows the bubble
      let mut tip = fresh(div_flex);
      style(g, style_mut(tip.ptr()), |s| {
         s.byte(g.position, 1);
         for &i in &g.inset {
            s.len(i, 0);
         }
         s.float(g.opacity, 0.0);
      });
      on_hover(g, &mut tip, "add-attachments-plus-tip", blank, |s| s.float(g.opacity, 1.0));
      let mut a_any = AnyElement::new();
      div_any(a_any.ptr(), anchor.ptr());
      push_any(tip.ptr().add(g.children), a_any.ptr());

      let mut out = AnyElement::new();
      div_any(out.ptr(), tip.ptr());
      Some(out)
   }
}

// gpui's SharedString, tag 0x18 is a &'static str so discord never tries to free it
#[repr(C)]
struct SharedString {
   tag: u8,
   pad: [u8; 7],
   ptr: *const u8,
   len: usize,
}

impl SharedString {
   fn fixed(s: &'static str) -> Self {
      Self { tag: 0x18, pad: [0; 7], ptr: s.as_ptr(), len: s.len() }
   }
}

// percent lengths have a 2 tag
fn fraction(f: f32) -> u64 {
   (u64::from(f.to_bits()) << 32) | 2
}

// gpui lengths: rems in the top 32 bits with a 1 tag so they follow discord's zoom
fn rems(r: f32) -> u64 {
   (u64::from(r.to_bits()) << 32) | 1
}

struct Style {
   ptr:   *mut u8,
   bytes: usize,
}

impl Style {
   fn put<T>(&self, at: usize, v: T) {
      if at + size_of::<T>() <= self.bytes {
         unsafe { self.ptr.add(at).cast::<T>().write_unaligned(v) };
      }
   }
   fn byte(&self, at: usize, v: u8) {
      self.put(at, v);
   }
   fn len(&self, at: usize, v: u64) {
      self.put(at, v);
   }
   fn float(&self, at: usize, v: f32) {
      self.put(at, 1u32);
      self.put(at + 4, v);
   }
   fn hsla(&self, at: usize, v: [f32; 4]) {
      self.put(at, 1u32);
      self.put(at + 4, v);
   }
}

fn style(g: &Gpui, ptr: *mut u8, f: impl FnOnce(&Style)) {
   if !ptr.is_null() {
      f(&Style { ptr, bytes: g.style_bytes });
   }
}

// reads what sunbird already found in this exact discord build. its addresses are saved
// against where the code section started back then, so shift them to where it is now
fn load_locators(api: &Api) -> Option<Gpui> {
   let home = query(api, "home")?;
   let text = std::fs::read_to_string(std::path::Path::new(&home).join("locators.json")).ok()?;
   let v: serde_json::Value = serde_json::from_str(&text).ok()?;
   let saved = v.get("base")?.as_u64()? as usize;
   let exe_len = std::fs::metadata(std::env::current_exe().ok()?).ok()?.len();
   // the key has the exe size in it, if it's a different discord build the addresses are junk
   let key = v.get("key")?.as_str()?;
   if key.split(':').nth(1)? != exe_len.to_string() {
      return None;
   }
   let now = paste::code_start()?;
   let at = |n: u64| (n as usize).wrapping_sub(saved).wrapping_add(now);
   let r = v.get("results")?;
   let ok = |k: &str| r.get(k)?.get("Ok").cloned();
   let gpui = ok("locate::gpui::gpui")?;
   let lay = ok("gpui_layout::gpui_layouts")?;
   let modal = ok("modal::modal")?;
   let svg = ok("svg::svg_builders")?;
   let a = |o: &serde_json::Value, k: &str| o.get(k)?.as_u64().map(at);
   let n = |o: &serde_json::Value, k: &str| o.get(k)?.as_u64().map(|x| x as usize);
   let pair = |o: &serde_json::Value, k: &str| -> Option<[usize; 2]> {
      let l = o.get(k)?.as_array()?;
      Some([l.first()?.as_u64()? as usize, l.get(1)?.as_u64()? as usize])
   };
   let quad = |o: &serde_json::Value, k: &str| -> Option<[usize; 4]> {
      let l = o.get(k)?.as_array()?;
      Some([l.first()?.as_u64()? as usize, l.get(1)?.as_u64()? as usize, l.get(2)?.as_u64()? as usize, l.get(3)?.as_u64()? as usize])
   };
   let style = lay.get("style")?;
   let div = lay.get("div")?;
   let dismiss = modal.get("dismiss")?;
   // listener_push is either a bare address or {"Call": addr}, only the call kind is handled
   let push = dismiss.get("listener_push")?;
   let push = push.as_u64().or_else(|| push.get("Call")?.as_u64()).map(at)?;
   Some(Gpui {
      caller_loc:    a(&gpui, "caller_loc")?,
      div_new:       a(&gpui, "div_new")?,
      div_flex:      a(&gpui, "div_flex")?,
      div_style_mut: a(&gpui, "div_style_mut")?,
      div_push_any:  a(&gpui, "div_push_any")?,
      svg_new:       a(&svg, "new")?,
      svg_path:      a(&svg, "path")?,
      svg_into_any:  a(&svg, "into_any")?,
      svg_style_box: n(&svg, "style_box")?,
      listener_push: push,
      is_hovered:    a(dismiss, "hitbox_is_hovered")?,
      mouse_down:    n(dismiss, "mouse_down_listeners")?,
      interactivity: n(div, "interactivity")?,
      children:      n(div, "children")?,
      align_items:   n(style, "align_items")?,
      mouse_cursor:  n(style, "mouse_cursor")?,
      size:          pair(style, "size")?,
      flex_shrink:   n(style, "flex_shrink")?,
      text_color:    n(style, "text_color")?,
      style_bytes:   n(style, "bytes")?,
      div_into_any:  a(&gpui, "div_into_any")?,
      position:      n(style, "position")?,
      inset:         quad(style, "inset")?,
      padding:       quad(style, "padding")?,
      corner_radii:  quad(style, "corner_radii")?,
      str_into_any:  a(&gpui, "str_into_any")?,
      opacity:       n(style, "opacity")?,
      font_size:     n(style, "font_size")?,
      line_height:   n(style, "line_height")?,
      margin:        quad(style, "margin")?,
      white_space:   n(style, "white_space")?,
      justify:       n(style, "justify_content")?,
      font_weight:   n(style, "font_weight")?,
      background:    n(style, "background")?,
      hover:         (|| {
         let h = ok("gpui::hover_style")?;
         // a null default means sunbird copies a blank style instead, we do the same
         Some(Hover {
            slot:   n(&h, "slot")?,
            alloc:  a(&gpui, "alloc_or_oom")?,
            div_id: a(&modal, "div_id")?,
         })
      })(),
   })
}

// sunbird answers a few questions thru api.query, "home" is its data folder
fn query(api: &Api, what: &str) -> Option<String> {
   if api.query == 0 {
      return None;
   }
   type Reply = unsafe extern "C" fn(*mut c_void, *const u8, usize);
   type Query = unsafe extern "C" fn(usize, *const u8, usize, Reply, *mut c_void) -> i32;
   unsafe extern "C" fn take(slot: *mut c_void, bytes: *const u8, len: usize) {
      let out = unsafe { &mut *(slot as *mut Vec<u8>) };
      out.extend_from_slice(unsafe { std::slice::from_raw_parts(bytes, len) });
   }
   let q: Query = unsafe { std::mem::transmute(api.query) };
   let mut out = Vec::<u8>::new();
   let rc = unsafe { q(api.context, what.as_ptr(), what.len(), take, (&mut out as *mut Vec<u8>).cast()) };
   if rc != 0 {
      return None;
   }
   let raw = String::from_utf8_lossy(&out).to_string();
   // might come back as a json string with escaped backslashes or just plain text
   Some(serde_json::from_str::<String>(&raw).unwrap_or(raw))
}
