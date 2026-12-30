use crate::bridge::WindowError;
use crate::dpi::{
    find_top_level_window_for_pids, get_extended_frame_bounds, get_monitor_work_area,
    get_window_dpi, is_candidate_app_window,
};
use crate::geometry::RectPx;
use std::cell::RefCell;
use std::ffi::c_void;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{mpsc, Arc, RwLock};
use std::thread::JoinHandle;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, GetWindowThreadProcessId, IsWindow, PeekMessageW,
    PostThreadMessageW, TranslateMessage, EVENT_OBJECT_CREATE, EVENT_OBJECT_DESTROY,
    EVENT_OBJECT_HIDE, EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_SHOW, EVENT_SYSTEM_MINIMIZEEND,
    EVENT_SYSTEM_MINIMIZESTART, MSG, OBJID_WINDOW, PM_NOREMOVE, WINEVENT_OUTOFCONTEXT,
    WINEVENT_SKIPOWNPROCESS, WM_QUIT,
};

const CHILDID_SELF: i32 = 0;

/// Lifecycle and geometry events emitted by [`NativeWindowTracker`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WindowTrackerEvent {
    Attached(usize),
    BoundsChanged {
        hwnd: usize,
        rect: RectPx,
        work_area: RectPx,
        dpi: u32,
    },
    Minimized(usize),
    Restored(usize),
    Hidden(usize),
    Closed(usize),
}

enum TrackTarget {
    Hwnd(usize),
    Pids(Arc<RwLock<Vec<u32>>>),
}

struct TrackerState {
    target: TrackTarget,
    attached_hwnd: Option<usize>,
    on_event: Arc<dyn Fn(WindowTrackerEvent) + Send + Sync>,
}

thread_local! {
    static TRACKER_STATE: RefCell<Option<TrackerState>> = const { RefCell::new(None) };
}

struct TrackerStateGuard;

impl Drop for TrackerStateGuard {
    fn drop(&mut self) {
        TRACKER_STATE.with(|slot| {
            let _ = slot.borrow_mut().take();
        });
    }
}

struct HookGuard(HWINEVENTHOOK);

impl Drop for HookGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = UnhookWinEvent(self.0);
            }
        }
    }
}

fn bounds_event(hwnd: usize) -> Option<WindowTrackerEvent> {
    let rect = get_extended_frame_bounds(hwnd).ok()?;
    let work_area = get_monitor_work_area(hwnd).ok()?;
    let dpi = get_window_dpi(hwnd);
    Some(WindowTrackerEvent::BoundsChanged {
        hwnd,
        rect,
        work_area,
        dpi,
    })
}

fn handle_win_event(event: u32, hwnd: HWND, id_object: i32, id_child: i32) {
    if id_object != OBJID_WINDOW.0 || id_child != CHILDID_SELF || hwnd.0.is_null() {
        return;
    }
    let hwnd_usize = hwnd.0 as usize;

    let mut events_to_emit: Vec<WindowTrackerEvent> = Vec::with_capacity(2);
    let callback: Option<Arc<dyn Fn(WindowTrackerEvent) + Send + Sync>> = TRACKER_STATE.with(|slot| {
        let mut guard = slot.borrow_mut();
        let state = guard.as_mut()?;

        let matches_target = match &state.target {
            TrackTarget::Hwnd(target_hwnd) => hwnd_usize == *target_hwnd,
            TrackTarget::Pids(pids_lock) => {
                if state.attached_hwnd == Some(hwnd_usize) {
                    true
                } else {
                    let mut pid = 0u32;
                    unsafe {
                        GetWindowThreadProcessId(hwnd, Some(&mut pid));
                    }
                    let pids = pids_lock.read().unwrap_or_else(|e| e.into_inner());
                    pids.contains(&pid)
                }
            }
        };
        if !matches_target {
            return None;
        }

        match event {
            EVENT_OBJECT_CREATE | EVENT_OBJECT_SHOW => {
                if state.attached_hwnd.is_none() {
                    let can_attach = match &state.target {
                        TrackTarget::Hwnd(_) => true,
                        TrackTarget::Pids(_) => is_candidate_app_window(hwnd).is_some(),
                    };
                    if can_attach {
                        state.attached_hwnd = Some(hwnd_usize);
                        events_to_emit.push(WindowTrackerEvent::Attached(hwnd_usize));
                        if let Some(evt) = bounds_event(hwnd_usize) {
                            events_to_emit.push(evt);
                        }
                    }
                } else if state.attached_hwnd == Some(hwnd_usize) && event == EVENT_OBJECT_SHOW {
                    if let Some(evt) = bounds_event(hwnd_usize) {
                        events_to_emit.push(evt);
                    }
                }
            }
            EVENT_OBJECT_HIDE => {
                if state.attached_hwnd == Some(hwnd_usize) {
                    events_to_emit.push(WindowTrackerEvent::Hidden(hwnd_usize));
                }
            }
            EVENT_OBJECT_DESTROY => {
                if state.attached_hwnd == Some(hwnd_usize) {
                    state.attached_hwnd = None;
                    events_to_emit.push(WindowTrackerEvent::Closed(hwnd_usize));
                }
            }
            EVENT_OBJECT_LOCATIONCHANGE => {
                if state.attached_hwnd == Some(hwnd_usize) {
                    if let Some(evt) = bounds_event(hwnd_usize) {
                        events_to_emit.push(evt);
                    }
                }
            }
            EVENT_SYSTEM_MINIMIZESTART => {
                if state.attached_hwnd == Some(hwnd_usize) {
                    events_to_emit.push(WindowTrackerEvent::Minimized(hwnd_usize));
                }
            }
            EVENT_SYSTEM_MINIMIZEEND => {
                if state.attached_hwnd == Some(hwnd_usize) {
                    events_to_emit.push(WindowTrackerEvent::Restored(hwnd_usize));
                    if let Some(evt) = bounds_event(hwnd_usize) {
                        events_to_emit.push(evt);
                    }
                }
            }
            _ => {}
        }

        if events_to_emit.is_empty() {
            None
        } else {
            Some(Arc::clone(&state.on_event))
        }
    });

    if let Some(cb) = callback {
        for evt in events_to_emit {
            cb(evt);
        }
    }
}

unsafe extern "system" fn win_event_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _id_event_thread: u32,
    _dwms_event_time: u32,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        handle_win_event(event, hwnd, id_object, id_child);
    }));
}

/// Out-of-process, DLL-free `SetWinEventHook` window tracker running on a dedicated message-pump thread.
pub struct NativeWindowTracker {
    thread_id: u32,
    join: Option<JoinHandle<()>>,
}

impl NativeWindowTracker {
    /// Tracks top-level windows belonging to any PID in `pids`.
    pub fn start_for_pids(
        pids: Arc<RwLock<Vec<u32>>>,
        on_event: Arc<dyn Fn(WindowTrackerEvent) + Send + Sync>,
    ) -> Result<Self, WindowError> {
        Self::start_inner(TrackTarget::Pids(pids), on_event)
    }

    /// Tracks a single known top-level window handle.
    pub fn start_for_hwnd(
        hwnd: usize,
        on_event: Arc<dyn Fn(WindowTrackerEvent) + Send + Sync>,
    ) -> Result<Self, WindowError> {
        if hwnd == 0 || !unsafe { IsWindow(HWND(hwnd as *mut c_void)).as_bool() } {
            return Err(WindowError::InvalidWindowHandle(hwnd));
        }
        Self::start_inner(TrackTarget::Hwnd(hwnd), on_event)
    }

    fn start_inner(
        target: TrackTarget,
        on_event: Arc<dyn Fn(WindowTrackerEvent) + Send + Sync>,
    ) -> Result<Self, WindowError> {
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<u32, WindowError>>(1);
        let join = std::thread::Builder::new()
            .name("kiln-window-tracker".into())
            .spawn(move || {
                // Force creation of this thread's Win32 message queue before sharing thread_id.
                let mut msg = MSG::default();
                unsafe {
                    let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
                }
                let thread_id = unsafe { GetCurrentThreadId() };

                let initial_hwnd = match &target {
                    TrackTarget::Hwnd(hwnd) => Some(*hwnd),
                    TrackTarget::Pids(pids_lock) => {
                        let pids = pids_lock.read().unwrap_or_else(|e| e.into_inner()).clone();
                        find_top_level_window_for_pids(&pids)
                    }
                };

                TRACKER_STATE.with(|slot| {
                    *slot.borrow_mut() = Some(TrackerState {
                        target,
                        attached_hwnd: initial_hwnd,
                        on_event: Arc::clone(&on_event),
                    });
                });
                let _state_guard = TrackerStateGuard;

                let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
                let hook_minimize = unsafe {
                    SetWinEventHook(
                        EVENT_SYSTEM_MINIMIZESTART,
                        EVENT_SYSTEM_MINIMIZEEND,
                        None,
                        Some(win_event_proc),
                        0,
                        0,
                        flags,
                    )
                };
                if hook_minimize.is_invalid() {
                    let _ = ready_tx.send(Err(WindowError::Tracker(
                        "SetWinEventHook (minimize range) failed".into(),
                    )));
                    return;
                }
                let _min_guard = HookGuard(hook_minimize);

                let hook_object = unsafe {
                    SetWinEventHook(
                        EVENT_OBJECT_CREATE,
                        EVENT_OBJECT_LOCATIONCHANGE,
                        None,
                        Some(win_event_proc),
                        0,
                        0,
                        flags,
                    )
                };
                if hook_object.is_invalid() {
                    let _ = ready_tx.send(Err(WindowError::Tracker(
                        "SetWinEventHook (object range) failed".into(),
                    )));
                    return;
                }
                let _obj_guard = HookGuard(hook_object);

                if ready_tx.send(Ok(thread_id)).is_err() {
                    return;
                }

                if let Some(hwnd) = initial_hwnd {
                    on_event(WindowTrackerEvent::Attached(hwnd));
                }

                while unsafe { GetMessageW(&mut msg, None, 0, 0).as_bool() } {
                    unsafe {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
            })
            .map_err(|e| WindowError::Tracker(format!("failed to spawn tracker thread: {e}")))?;

        match ready_rx.recv() {
            Ok(Ok(thread_id)) => Ok(Self {
                thread_id,
                join: Some(join),
            }),
            Ok(Err(err)) => {
                let _ = join.join();
                Err(err)
            }
            Err(_) => {
                let _ = join.join();
                Err(WindowError::Tracker(
                    "tracker thread exited before completing initialization".into(),
                ))
            }
        }
    }

    /// Posts `WM_QUIT` to the hook message loop, waits for teardown, and releases all hooks.
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        if let Some(join) = self.join.take() {
            if self.thread_id != 0 {
                unsafe {
                    let _ = PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
                }
                self.thread_id = 0;
            }
            let _ = join.join();
        }
    }
}

impl Drop for NativeWindowTracker {
    fn drop(&mut self) {
        self.shutdown();
    }
}
