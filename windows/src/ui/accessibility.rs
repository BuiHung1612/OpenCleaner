//! Native Windows UI Automation for the painted surface. AccessKit owns COM and
//! native UIA events; this window tracks Win32 focus and handles requests on its GUI thread.
use accesskit::{Action, ActionHandler, ActionRequest, ActivationHandler, TreeId, TreeUpdate};
use accesskit_windows::Adapter;
use std::cell::{Cell, RefCell};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::UpdateWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetFocus, IsWindowEnabled, SetFocus};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, PostMessageW, WM_APP, WM_ENTERMENULOOP, WM_ENTERSIZEMOVE, WM_EXITMENULOOP,
    WM_EXITSIZEMOVE, WM_KILLFOCUS, WM_NULL,
};

pub const WM_ACCESS: u32 = WM_APP + 2;
thread_local! {
    static ENABLED: Cell<bool> = const { Cell::new(false) };
    static BRIDGE: RefCell<Option<Bridge>> = const { RefCell::new(None) };
    static REQUESTS: RefCell<Option<Receiver<ActionRequest>>> = const { RefCell::new(None) };
}

struct Bridge {
    adapter: Adapter,
    activation: Activate,
    focused: bool,
    native_menu: bool,
    resizing: bool,
}

pub fn active() -> bool {
    ENABLED.with(Cell::get)
}

struct Activate(usize);
impl ActivationHandler for Activate {
    fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
        ENABLED.set(true);
        // AccessKit supplies a placeholder while we request the first semantic paint.
        super::invalidate(self.0 as HWND);
        None
    }
}

struct Requests(usize, SyncSender<ActionRequest>);
impl ActionHandler for Requests {
    fn do_action(&mut self, r: ActionRequest) {
        if r.target_tree != TreeId::ROOT || !matches!(r.action, Action::Click | Action::Focus | Action::Expand | Action::Collapse) {
            return;
        }
        if self.1.try_send(r).is_ok() {
            // No pointers or commands in public window messages. The owned, bounded
            // queue also handles UIA calls coming from other threads.
            unsafe { PostMessageW(self.0 as HWND, WM_ACCESS, 0, 0) };
        }
    }
}

fn host_has_focus(hwnd: HWND) -> bool {
    // GetFocus belongs to this GUI thread. A background window must not claim focus
    // even if its input queue still remembers the HWND.
    unsafe { GetForegroundWindow() == hwnd && GetFocus() == hwnd && IsWindowEnabled(hwnd) != 0 }
}

pub fn install(hwnd: HWND) {
    let (send, recv) = sync_channel(64);
    REQUESTS.replace(Some(recv));
    let focused = host_has_focus(hwnd);
    // Initialize the adapter before showing the window: initializing UIA while in
    // WM_GETOBJECT can cause a nested request before the provider exists.
    let adapter = Adapter::new(accesskit_windows::HWND(hwnd), focused, Requests(hwnd as usize, send));
    BRIDGE.replace(Some(Bridge {
        adapter, activation: Activate(hwnd as usize), focused, native_menu: false, resizing: false,
    }));
}

pub fn object(wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    let result = BRIDGE.with(|cell| {
        let mut slot = cell.try_borrow_mut().ok()?;
        let Bridge { adapter, activation, .. } = slot.as_mut()?;
        adapter.handle_wm_getobject(accesskit_windows::WPARAM(wparam), accesskit_windows::LPARAM(lparam), activation)
    });
    // Converting to LRESULT calls into UIA, which can synchronously send WM_GETOBJECT.
    // No bridge or app-state borrow may be held across that call.
    result.map(|pending| {
        let result: accesskit_windows::LRESULT = pending.into();
        result.0
    })
}

pub fn sync_focus(hwnd: HWND, message: u32) {
    let events = BRIDGE.with(|cell| {
        let mut slot = cell.try_borrow_mut().ok()?;
        let bridge = slot.as_mut()?;
        match message {
            WM_ENTERMENULOOP => bridge.native_menu = true,
            WM_EXITMENULOOP => bridge.native_menu = false,
            WM_ENTERSIZEMOVE => bridge.resizing = true,
            WM_EXITSIZEMOVE => bridge.resizing = false,
            _ => {}
        }
        let focused = message != WM_KILLFOCUS && !bridge.native_menu && !bridge.resizing && host_has_focus(hwnd);
        if bridge.focused == focused { return None; }
        bridge.focused = focused;
        bridge.adapter.update_window_focus_state(focused)
    });
    if let Some(events) = events { events.raise(); }
}

pub fn publish(hwnd: HWND, update: TreeUpdate) {
    // Don't depend on SetFocus emitting a second WM_SETFOCUS when the HWND
    // already owns focus. Reconcile the actual HWND whenever publishing a frame.
    sync_focus(hwnd, WM_NULL);
    let events = BRIDGE.with(|cell| {
        let mut slot = cell.try_borrow_mut().ok()?;
        slot.as_mut()?.adapter.update_if_active(|| update)
    });
    if let Some(events) = events { events.raise(); }
}

pub fn dispatch(hwnd: HWND) {
    let req = REQUESTS.with_borrow(|q| q.as_ref().and_then(|rx| rx.try_recv().ok()));
    let Some(req) = req else { return };
    if unsafe { IsWindowEnabled(hwnd) } == 0 { return; } // Do not operate behind a modal confirmation.
    // Input and job completion can precede this request while WM_PAINT is still
    // coalesced. Reconcile the current page before acting on a provider's node ID.
    super::invalidate(hwnd);
    unsafe { UpdateWindow(hwnd) };
    let focus_only = req.action == Action::Focus;
    let result = super::with(|st| {
        let action = st.access_target(req.target_node, req.action)?;
        let focus = if focus_only { st.access_focus_update(req.target_node) } else { None };
        Some((action, focus))
    }).flatten();
    let Some((action, focus)) = result else { return };
    if focus_only {
        // Publish the exact virtual control before Win32 sends any new host focus
        // notification, and don't wait for a display repaint to tell the client.
        if let Some(update) = focus { publish(hwnd, update); }
        if unsafe { GetForegroundWindow() == hwnd && GetFocus() != hwnd } {
            unsafe { SetFocus(hwnd) };
        }
        sync_focus(hwnd, WM_NULL);
    } else {
        super::pages::perform(hwnd, action);
    }
    super::invalidate(hwnd);
}
