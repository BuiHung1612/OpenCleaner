//! Native Windows UI Automation for the painted surface. AccessKit owns COM, HWND
//! subclassing, and native focus events. Only the GUI thread reads the actual page.
use accesskit::{Action, ActionHandler, ActionRequest, ActivationHandler, TreeId, TreeUpdate};
use accesskit_windows::SubclassingAdapter;
use std::cell::{Cell, RefCell};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{IsWindowEnabled, SetFocus};
use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

pub const WM_ACCESS: u32 = WM_APP + 2;
thread_local! {
    static ENABLED: Cell<bool> = const { Cell::new(false) };
    static BRIDGE: RefCell<Option<SubclassingAdapter>> = const { RefCell::new(None) };
    static REQUESTS: RefCell<Option<Receiver<ActionRequest>>> = const { RefCell::new(None) };
}
pub fn active() -> bool { ENABLED.with(Cell::get) }

struct Activate(usize);
impl ActivationHandler for Activate {
    fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
        ENABLED.set(true);
        super::invalidate(self.0 as HWND);
        None
    }
}
struct Requests(usize, SyncSender<ActionRequest>);
impl ActionHandler for Requests {
    fn do_action(&mut self, r: ActionRequest) {
        if r.target_tree != TreeId::ROOT || !matches!(r.action, Action::Click | Action::Focus | Action::Expand | Action::Collapse) { return; }
        if self.1.try_send(r).is_ok() {
            // No pointers or commands in public window messages. The owned, bounded
            // queue also handles UIA calls coming from other threads.
            unsafe { PostMessageW(self.0 as HWND, WM_ACCESS, 0, 0) };
        }
    }
}

pub fn install(hwnd: HWND) {
    let (send, recv) = sync_channel(64);
    REQUESTS.replace(Some(recv));
    let bridge = SubclassingAdapter::new(accesskit_windows::HWND(hwnd), Activate(hwnd as usize), Requests(hwnd as usize, send));
    BRIDGE.replace(Some(bridge));
}

pub fn publish(update: TreeUpdate) {
    let events = BRIDGE.with_borrow_mut(|b| b.as_mut().and_then(|a| a.update_if_active(|| update)));
    if let Some(events) = events { events.raise(); }
}

pub fn dispatch(hwnd: HWND) {
    let req = REQUESTS.with_borrow(|q| q.as_ref().and_then(|rx| rx.try_recv().ok()));
    let Some(req) = req else { return };
    if unsafe { IsWindowEnabled(hwnd) } == 0 { return; } // Do not operate behind a modal confirmation.
    // Mouse and keyboard input and job completion can precede this message while
    // WM_PAINT is still coalesced. Reconcile against the current page before acting.
    super::invalidate(hwnd);
    unsafe { windows_sys::Win32::Graphics::Gdi::UpdateWindow(hwnd) };
    let action = super::with(|st| st.access_target(req.target_node, req.action)).flatten();
    if let Some(a) = action {
        unsafe { SetFocus(hwnd) };
        if req.action != Action::Focus { super::pages::perform(hwnd, a); }
        super::invalidate(hwnd);
    }
}
