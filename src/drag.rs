//! Dragging files out of the search window, into Explorer, a web page or any
//! other app. GPUI doesn't have this on Windows, so this is Windows' own drag
//! and drop, with the shell's data for the files.
//!
//! A row says it was pressed ([`press`]); [`watcher`], in the window's root,
//! sees the mouse go far enough for a drag and starts one. Up to then nothing
//! changes for the row: letting go is a click.
//!
//! Windows runs the drag in a message loop of its own, in which GPUI goes on
//! drawing and running tasks. It must start where GPUI isn't in the middle of
//! anything, so a timer starts it, from the thread's message loop ([`run`]).

use crate::spotlight;
use futures::channel::oneshot;
use gpui_kit::*;
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;
use windows::core::HSTRING;
use windows::Win32::System::Com::{IDataObject, DVASPECT_CONTENT, FORMATETC, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL};
use windows::Win32::System::Ole::{DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_NONE};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{BHID_DataObject, ILFree, SHCreateShellItemArrayFromIDLists, SHDoDragDrop, SHParseDisplayName};
use windows_sys::Win32::Foundation::{GlobalFree, HWND, POINT};
use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, GetKeyState, SetCapture, VK_ESCAPE, VK_LBUTTON};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

/// How far the mouse goes, held down, before it's a drag. More than Windows'
/// own 4 pixels: rows open on a click, and a click may slip a little.
const FAR: f32 = 6.;

type Files = Rc<dyn Fn() -> Vec<PathBuf>>;
type Failed = Rc<dyn Fn(String, &mut App)>;

/// The mouse went down on something with files.
struct Press {
    at: Point<Pixels>,
    files: Files,
    failed: Failed,
}

/// A drag for the timer to start: the window, the files and who waits.
type Job = (HWND, Vec<Pidl>, oneshot::Sender<Result<DROPEFFECT, String>>);

thread_local! {
    static PRESSED: RefCell<Option<Press>> = const { RefCell::new(None) };
    static BUSY: Cell<bool> = const { Cell::new(false) };
    static JOB: RefCell<Option<Job>> = const { RefCell::new(None) };
}

/// Files are being dragged out: the window stays, whatever has the focus, and
/// takes no keys (Esc is the drag's).
pub fn busy() -> bool {
    BUSY.get()
}

struct Busy;

impl Drop for Busy {
    fn drop(&mut self) {
        BUSY.set(false);
    }
}

/// From a left mouse down: if the mouse goes on to drag, it takes `files`,
/// asked for only then; none, and it's no drag. `failed` shows what went wrong.
pub fn press(at: Point<Pixels>, files: impl Fn() -> Vec<PathBuf> + 'static, failed: impl Fn(String, &mut App) + 'static) {
    PRESSED.set(Some(Press { at, files: Rc::new(files), failed: Rc::new(failed) }));
}

/// Whether the mouse, held down at `from`, is dragging now it's at `to`.
fn is_far(from: Point<Pixels>, to: Point<Pixels>) -> bool {
    f32::hypot((to.x - from.x).into(), (to.y - from.y).into()) > FAR
}

/// Follows the mouse after a [`press`], in the whole window and outside it.
pub fn watcher() -> impl IntoElement {
    canvas(
        |_, _, _| {},
        |_, _, window, _| {
            window.on_mouse_event(|_: &MouseDownEvent, phase, _, _| {
                if phase == DispatchPhase::Capture {
                    PRESSED.take(); // before the row under it says it's this one
                }
            });
            window.on_mouse_event(|_: &MouseUpEvent, phase, _, _| {
                if phase == DispatchPhase::Capture {
                    PRESSED.take();
                }
            });
            window.on_mouse_event(|ev: &MouseMoveEvent, phase, _, cx| {
                if phase != DispatchPhase::Capture {
                    return;
                }
                let held = ev.pressed_button == Some(MouseButton::Left);
                if let Some(press) = PRESSED.take() {
                    if held && !is_far(press.at, ev.position) {
                        PRESSED.set(Some(press));
                    } else if held {
                        start(press, cx);
                    }
                }
            });
        },
    )
    .absolute()
    .size_0()
}

fn start(press: Press, cx: &mut App) {
    let files = (press.files)();
    if files.is_empty() || BUSY.replace(true) {
        return;
    }
    let busy = Busy;
    let ready = prepare(files);
    cx.spawn(async move |cx| {
        let h = spotlight::find();
        // It's no click any more. The mouse stays ours until the drag has it.
        let_go(h);
        if held() {
            unsafe { SetCapture(h) };
        }
        let dragged = match ready.await.unwrap_or_else(|_| Err("Could not start a thread for the drag.".into())) {
            Ok(files) => run(h, files).await,
            Err(e) => Err(e),
        };
        let effect = dragged.unwrap_or_else(|e| {
            cx.update(|cx| (press.failed)(e, cx));
            DROPEFFECT_NONE
        });
        // Back in our own window is no drop.
        let dropped = effect != DROPEFFECT_NONE && !is_over(h);
        let pause = || cx.background_executor().timer(Duration::from_millis(20));
        if !dropped {
            // The Esc that ended it isn't for the window, however long it's held.
            while unsafe { GetAsyncKeyState(VK_ESCAPE as i32) } < 0 {
                pause().await;
            }
            // The drag may have brought another window up on its way.
            for _ in 0..5 {
                if unsafe { GetForegroundWindow() == h || IsWindowVisible(h) == 0 } {
                    break;
                }
                unsafe { SetForegroundWindow(h) };
                pause().await;
            }
            pause().await; // GPUI hears of it in a task
        }
        drop(busy);
        if dropped || unsafe { GetForegroundWindow() != h || IsWindowVisible(h) == 0 } {
            cx.update(spotlight::shell::leave);
        }
    })
    .detach();
}

/// The left button (the right one, if they're swapped), as of the messages
/// this thread has handled.
fn held() -> bool {
    (unsafe { GetKeyState(VK_LBUTTON as i32) }) < 0
}

/// Tells GPUI the button went up, far outside the window: what was pressed is
/// let go of, and it's a click on nothing. Not from inside a GPUI update.
fn let_go(h: HWND) {
    let outside = (-32000i16) as u16 as isize;
    unsafe { SendMessageW(h, WM_LBUTTONUP, 0, outside << 16 | outside) };
}

fn is_over(h: HWND) -> bool {
    unsafe {
        let mut p = POINT { x: 0, y: 0 };
        GetCursorPos(&mut p) != 0 && GetAncestor(WindowFromPoint(p), GA_ROOT) == h
    }
}

/// A file as the shell names it. Plain memory, any thread's.
struct Pidl(*mut ITEMIDLIST);

unsafe impl Send for Pidl {}

impl Drop for Pidl {
    fn drop(&mut self) {
        unsafe { ILFree(Some(self.0)) };
    }
}

impl Pidl {
    /// None if the file is gone. May wait for its disk. COM must be initialized.
    fn of(file: &Path) -> Option<Pidl> {
        if !file.exists() {
            return None;
        }
        let mut p = std::ptr::null_mut();
        unsafe { SHParseDisplayName(&HSTRING::from(file.as_os_str()), None, &mut p, 0, None) }.ok()?;
        (!p.is_null()).then_some(Pidl(p))
    }
}

/// Those of `files` that are still there, found on a thread of its own.
fn prepare(files: Vec<PathBuf>) -> oneshot::Receiver<Result<Vec<Pidl>, String>> {
    let (tx, rx) = oneshot::channel();
    // If the thread can't start, `tx` is dropped and the receiver says so.
    let _ = std::thread::Builder::new().name("drag".into()).spawn(move || {
        let _com = spotlight::sources::apps::ComApartment::enter();
        let _ = tx.send(there(&files));
    });
    rx
}

fn there(files: &[PathBuf]) -> Result<Vec<Pidl>, String> {
    let found: Vec<Pidl> = files.iter().filter_map(|f| Pidl::of(f)).collect();
    match (found.is_empty(), files) {
        (false, _) => Ok(found),
        (_, [one]) => Err(format!("{} is gone.", one.display())),
        _ => Err("These files are gone.".into()),
    }
}

/// What the shell gives for the files, as when Explorer drags them.
fn data(files: &[Pidl]) -> windows::core::Result<IDataObject> {
    let list: Vec<*const ITEMIDLIST> = files.iter().map(|f| f.0 as *const _).collect();
    unsafe {
        let data: IDataObject = SHCreateShellItemArrayFromIDLists(&list)?.BindToHandler(None, &BHID_DataObject)?;
        if let Err(e) = prefer_copy(&data) {
            crate::log!("drag: can't ask for a copy: {e}");
        }
        Ok(data)
    }
}

fn drop_effect_format() -> FORMATETC {
    FORMATETC { cfFormat: crate::clip::register("Preferred DropEffect") as u16, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 }
}

/// Of a copy and a link, a copy unless the user holds the keys for the other.
unsafe fn prefer_copy(data: &IDataObject) -> windows::core::Result<()> {
    unsafe {
        let mem = GlobalAlloc(GMEM_MOVEABLE, 4);
        let p = if mem.is_null() { std::ptr::null_mut() } else { GlobalLock(mem) as *mut u32 };
        if p.is_null() {
            return Err(windows::core::Error::from_thread());
        }
        *p = DROPEFFECT_COPY.0;
        GlobalUnlock(mem);
        let medium = STGMEDIUM { tymed: TYMED_HGLOBAL.0 as u32, u: STGMEDIUM_0 { hGlobal: windows::Win32::Foundation::HGLOBAL(mem) }, pUnkForRelease: std::mem::ManuallyDrop::new(None) };
        // It's the data's then.
        data.SetData(&drop_effect_format(), &medium, true).inspect_err(|_| {
            GlobalFree(mem);
        })
    }
}

/// Drags the files until they're dropped or it's cancelled (no effect). Never
/// a move: the originals stay.
async fn run(h: HWND, files: Vec<Pidl>) -> Result<DROPEFFECT, String> {
    let (tx, rx) = oneshot::channel();
    JOB.set(Some((h, files, tx)));
    if unsafe { SetTimer(std::ptr::null_mut(), 0, USER_TIMER_MINIMUM, Some(due)) } == 0 {
        JOB.take();
        return Err("Could not start the drag.".into());
    }
    rx.await.unwrap_or_else(|_| Err("Could not start the drag.".into()))
}

unsafe extern "system" fn due(_: HWND, _: u32, timer: usize, _: u32) {
    unsafe { KillTimer(std::ptr::null_mut(), timer) };
    let Some((h, files, done)) = JOB.take() else { return };
    let result = if held() {
        let hwnd = windows::Win32::Foundation::HWND(h);
        // Without a source of ours the shell's is used: Esc cancels, and the
        // cursor says what a drop would do.
        let dragged = data(&files).and_then(|data| unsafe { SHDoDragDrop(Some(hwnd), &data, None, DROPEFFECT_COPY | DROPEFFECT_LINK) });
        let_go(h);
        dragged.map_err(|e| format!("Could not drag: {}", e.message()))
    } else {
        Ok(DROPEFFECT_NONE) // let go of already
    };
    let _ = done.send(result);
}

#[cfg(test)]
mod tests {
    // not `*`: gpui-kit has a `test` macro of its own
    use super::{data, drop_effect_format, is_far, there, FORMATETC, FAR};
    use gpui_kit::{point, px};
    use windows::Win32::System::Ole::{ReleaseStgMedium, DROPEFFECT_COPY};
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalUnlock};
    use windows_sys::Win32::UI::Shell::DragQueryFileW;

    #[test]
    fn a_slip_is_still_a_click() {
        let from = point(px(100.), px(100.));
        assert!(!is_far(from, from) && !is_far(from, point(px(103.), px(97.))));
        assert!(is_far(from, point(px(100. - FAR - 1.), px(100.))) && is_far(from, point(px(-50.), px(700.))));
    }

    #[test]
    fn the_shell_s_data_has_the_files_still_there() {
        let _com = crate::spotlight::sources::apps::ComApartment::enter();
        let dir = std::env::temp_dir().join(format!("drawer-drag-test-{}", std::process::id()));
        let sub = dir.join("a folder שלום");
        std::fs::create_dir_all(&sub).unwrap();
        // in two folders, and a folder itself
        let (one, two, gone) = (dir.join("one.txt"), sub.join("two & 2.png"), dir.join("gone.txt"));
        std::fs::write(&one, "1").unwrap();
        std::fs::write(&two, "2").unwrap();
        assert_eq!(there(&[gone.clone()]).err(), Some(format!("{} is gone.", gone.display())));
        assert!(there(&[gone.clone(), gone.clone()]).is_err());

        let files = there(&[one.clone(), gone, two.clone(), sub.clone()]).ok().unwrap();
        let data = data(&files).unwrap();
        let names = unsafe {
            let hdrop = FORMATETC { cfFormat: 15, ..drop_effect_format() }; // CF_HDROP
            let mut medium = data.GetData(&hdrop).unwrap();
            let h = medium.u.hGlobal.0;
            let names: Vec<String> = (0..DragQueryFileW(h, u32::MAX, std::ptr::null_mut(), 0))
                .map(|i| {
                    let mut name = [0u16; 1024];
                    let n = DragQueryFileW(h, i, name.as_mut_ptr(), name.len() as u32);
                    String::from_utf16_lossy(&name[..n as usize])
                })
                .collect();
            ReleaseStgMedium(&mut medium);
            names
        };
        // Windows may give the temp folder's long name for a short one.
        let long = |p: &std::path::Path| std::fs::canonicalize(p).unwrap();
        assert_eq!(names.iter().map(|n| long(n.as_ref())).collect::<Vec<_>>(), [long(&one), long(&two), long(&sub)]);
        unsafe {
            let mut medium = data.GetData(&drop_effect_format()).unwrap();
            let h = medium.u.hGlobal.0;
            assert_eq!(*(GlobalLock(h) as *const u32), DROPEFFECT_COPY.0);
            GlobalUnlock(h);
            ReleaseStgMedium(&mut medium);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
