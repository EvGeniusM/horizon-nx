use std::cell::Cell;
use std::collections::VecDeque;
use std::marker::PhantomData;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use crate::error::EventLoopError;
use crate::event::{self, StartCause};
use crate::event_loop::{self, ControlFlow, DeviceEvents};
use crate::window::{
    CustomCursor as RootCustomCursor, CustomCursorSource, Theme, WindowId as RootWindowId,
};

use super::input::InputState;
use super::{MonitorHandle, PlatformSpecificEventLoopAttributes, WindowId};

/// libnx `AppletFocusState` (switch/services/applet.h): only `IN_FOCUS` means the app is on
/// screen; `OUT_OF_FOCUS` (a library applet over it) and `BACKGROUND` (HOME/sleep) are not.
const FOCUS_IN: u32 = 1;

/// libnx `Event` (switch/kernel/event.h): a pair of kernel handles plus the autoclear flag.
#[repr(C)]
struct NxEvent {
    revent: u32,
    wevent: u32,
    autoclear: bool,
}

/// libnx `ViDisplay` (switch/services/vi.h).
#[repr(C)]
struct ViDisplay {
    display_id: u64,
    display_name: [u8; 0x40],
    initialized: bool,
}

unsafe extern "C" {
    fn viOpenDisplay(name: *const u8, display: *mut ViDisplay) -> u32;
    fn viGetDisplayVsyncEvent(display: *mut ViDisplay, event_out: *mut NxEvent) -> u32;
    fn eventWait(event: *mut NxEvent, timeout_ns: u64) -> u32;
    fn appletGetFocusState() -> u32;
}

/// The VI vsync wake source: the default display's vsync event, opened once per event loop.
/// `viOpenDisplay` is refcounted per display, so opening "Default" again alongside libnx's own
/// default `NWindow` is fine; if it fails the loop falls back to a 60 Hz timed wait.
struct Vsync {
    display: ViDisplay,
    event: NxEvent,
    open: bool,
}

impl Vsync {
    fn new() -> Self {
        let mut display = ViDisplay { display_id: 0, display_name: [0; 0x40], initialized: false };
        // SAFETY: viOpenDisplay writes the ViDisplay; the name is a valid NUL string.
        let rc = unsafe { viOpenDisplay(c"Default".as_ptr(), &mut display) };
        if rc != 0 {
            return Self { display, event: NxEvent { revent: 0, wevent: 0, autoclear: false }, open: false };
        }
        let mut event = NxEvent { revent: 0, wevent: 0, autoclear: false };
        // SAFETY: display is now initialized; viGetDisplayVsyncEvent writes a fresh event handle.
        let rc = unsafe { viGetDisplayVsyncEvent(&mut display, &mut event) };
        Self { display, event, open: rc == 0 }
    }

    /// Blocks until the next vsync signal, or `timeout` elapses. Returns false if the wait failed
    /// (no vsync source), so the caller can fall back to a timed sleep.
    fn wait(&mut self, timeout: Option<Duration>) -> bool {
        if !self.open {
            return false;
        }
        let timeout_ns = match timeout {
            Some(d) => u64::try_from(d.as_nanos()).unwrap_or(u64::MAX),
            None => u64::MAX,
        };
        // SAFETY: self.event holds a live vsync handle; eventWait only waits on it.
        unsafe { eventWait(&mut self.event, timeout_ns) == 0 }
    }
}

/// Windows created through [`Window::new`], in creation order; the loop emits their create events
/// once and redraws them every frame.
#[derive(Clone, Default)]
pub(super) struct WindowRegistry(pub(super) Arc<Mutex<VecDeque<WindowId>>>);

/// Set by `Window::request_redraw` (any thread) to ask the loop to redraw without waiting for the
/// next vsync. The loop clears it each frame; a set flag makes `ControlFlow::Wait` wake early.
#[derive(Clone, Default)]
pub(super) struct RedrawRequest(pub(super) Arc<AtomicBool>);

impl RedrawRequest {
    pub(super) fn request(&self) {
        self.0.store(true, Ordering::Relaxed);
    }
    fn take(&self) -> bool {
        self.0.swap(false, Ordering::Relaxed)
    }
}

pub struct EventLoop<T: 'static> {
    window_target: event_loop::ActiveEventLoop,
    user_events_sender: mpsc::Sender<T>,
    user_events_receiver: mpsc::Receiver<T>,
}

impl<T: 'static> EventLoop<T> {
    pub(crate) fn new(_: &PlatformSpecificEventLoopAttributes) -> Result<Self, EventLoopError> {
        let (user_events_sender, user_events_receiver) = mpsc::channel();

        Ok(Self {
            window_target: event_loop::ActiveEventLoop {
                p: ActiveEventLoop {
                    control_flow: Cell::new(ControlFlow::default()),
                    exit: Cell::new(false),
                    windows: WindowRegistry::default(),
                    redraw: RedrawRequest::default(),
                    input: Mutex::new(InputState::new()),
                },
                _marker: PhantomData,
            },
            user_events_sender,
            user_events_receiver,
        })
    }

    pub fn run<F>(self, mut event_handler_inner: F) -> Result<(), EventLoopError>
    where
        F: FnMut(event::Event<T>, &event_loop::ActiveEventLoop),
    {
        let mut event_handler =
            move |event: event::Event<T>, window_target: &event_loop::ActiveEventLoop| {
                event_handler_inner(event, window_target);
            };

        let mut start_cause = StartCause::Init;
        // Windows whose Resized/Moved create events have already been emitted.
        let mut announced: Vec<WindowId> = Vec::new();
        let mut vsync = Vsync::new();
        // The applet focus state the loop last reported, so focus changes become
        // Resumed/Suspended exactly once. libnx puts an application in SuspendHomeSleep, where
        // HOME suspends it without a message; the game's own applet handling (horizon-nx) sets
        // NoSuspend so focus is reported, and this reads it.
        let mut last_focus = unsafe { appletGetFocusState() };

        loop {
            event_handler(event::Event::NewEvents(start_cause), &self.window_target);

            if start_cause == StartCause::Init {
                event_handler(event::Event::Resumed, &self.window_target);
            }

            // Announce newly created windows once: first size, then position.
            let pending: Vec<WindowId> = {
                let windows = self.window_target.p.windows.0.lock().unwrap();
                windows.iter().copied().filter(|id| !announced.contains(id)).collect()
            };
            for id in pending {
                announced.push(id);
                event_handler(
                    event::Event::WindowEvent {
                        window_id: RootWindowId(id),
                        event: event::WindowEvent::Resized(
                            super::MonitorHandle.size().into(),
                        ),
                    },
                    &self.window_target,
                );
                event_handler(
                    event::Event::WindowEvent {
                        window_id: RootWindowId(id),
                        event: event::WindowEvent::Moved((0, 0).into()),
                    },
                    &self.window_target,
                );
            }

            while let Ok(event) = self.user_events_receiver.try_recv() {
                event_handler(event::Event::UserEvent(event), &self.window_target);
            }

            // Focus transitions become the application lifecycle: the app leaves the screen when
            // HOME/sleep/a library applet takes it, and returns when focus comes back.
            let focus = unsafe { appletGetFocusState() };
            if focus != last_focus {
                last_focus = focus;
                let in_focus = focus == FOCUS_IN;
                if in_focus {
                    event_handler(event::Event::Resumed, &self.window_target);
                } else {
                    event_handler(event::Event::Suspended, &self.window_target);
                }
                // The game tracks `self.focused` (which gates the camera and refuses to grab
                // an unfocused window) and clears held keys on `Focused(false)`. Mirror the
                // applet focus into that event for the one window, both directions, so a
                // return from HOME restores the camera and a loss of focus drops stuck keys.
                if let Some(id) = announced.first().copied() {
                    event_handler(
                        event::Event::WindowEvent {
                            window_id: RootWindowId(id),
                            event: event::WindowEvent::Focused(in_focus),
                        },
                        &self.window_target,
                    );
                }
            }

            // Poll HID once per frame and emit the diff as window/device events. The window id is
            // the first live window (homebrew has exactly one).
            let first_window = announced.first().copied();
            let events = self.window_target.p.input.lock().unwrap().poll();
            if let Some(id) = first_window {
                let id = RootWindowId(id);
                for k in events.keyboard {
                    // `logical_key` and `text` go to both the event and the platform supplement,
                    // so take them once and clone for the second use.
                    let logical = k.logical_key;
                    let text = k.text;
                    event_handler(
                        event::Event::WindowEvent {
                            window_id: id,
                            event: event::WindowEvent::KeyboardInput {
                                device_id: event::DeviceId::dummy(),
                                event: event::KeyEvent {
                                    physical_key: k.physical_key,
                                    logical_key: logical.clone(),
                                    location: crate::keyboard::KeyLocation::Standard,
                                    state: k.state,
                                    repeat: false,
                                    text: text.clone(),
                                    platform_specific: super::KeyEventExtra {
                                        key_without_modifiers: logical,
                                        text_with_all_modifiers: text,
                                    },
                                },
                                is_synthetic: false,
                            },
                        },
                        &self.window_target,
                    );
                }
                if let Some(m) = events.modifiers {
                    event_handler(
                        event::Event::WindowEvent {
                            window_id: id,
                            event: event::WindowEvent::ModifiersChanged(m.into()),
                        },
                        &self.window_target,
                    );
                }
                for (state, button) in events.mouse_buttons {
                    event_handler(
                        event::Event::WindowEvent {
                            window_id: id,
                            event: event::WindowEvent::MouseInput {
                                device_id: event::DeviceId::dummy(),
                                state,
                                button,
                            },
                        },
                        &self.window_target,
                    );
                }
                for lines in events.mouse_wheel {
                    event_handler(
                        event::Event::WindowEvent {
                            window_id: id,
                            event: event::WindowEvent::MouseWheel {
                                device_id: event::DeviceId::dummy(),
                                delta: event::MouseScrollDelta::LineDelta(0.0, lines as f32),
                                phase: event::TouchPhase::Moved,
                            },
                        },
                        &self.window_target,
                    );
                }
                if let Some((x, y)) = events.cursor_moved {
                    event_handler(
                        event::Event::WindowEvent {
                            window_id: id,
                            event: event::WindowEvent::CursorMoved {
                                device_id: event::DeviceId::dummy(),
                                position: (x, y).into(),
                            },
                        },
                        &self.window_target,
                    );
                }
                for touch in events.touch {
                    // The game reads `CursorMoved` for the HUD cursor and `MouseInput` for
                    // clicks; it ignores `WindowEvent::Touch`. Bridge touch into both so menus
                    // are usable with the touchscreen. `Started`/`Moved` move the cursor,
                    // `Started` presses, `Ended` releases. The `Touch` event is still delivered
                    // for any handler that wants it.
                    if touch.phase != event::TouchPhase::Ended {
                        event_handler(
                            event::Event::WindowEvent {
                                window_id: id,
                                event: event::WindowEvent::CursorMoved {
                                    device_id: event::DeviceId::dummy(),
                                    position: (touch.location.x, touch.location.y).into(),
                                },
                            },
                            &self.window_target,
                        );
                    }
                    let state = match touch.phase {
                        event::TouchPhase::Started => Some(event::ElementState::Pressed),
                        event::TouchPhase::Ended => Some(event::ElementState::Released),
                        event::TouchPhase::Moved | event::TouchPhase::Cancelled => None,
                    };
                    if let Some(state) = state {
                        event_handler(
                            event::Event::WindowEvent {
                                window_id: id,
                                event: event::WindowEvent::MouseInput {
                                    device_id: event::DeviceId::dummy(),
                                    state,
                                    button: event::MouseButton::Left,
                                },
                            },
                            &self.window_target,
                        );
                    }
                    event_handler(
                        event::Event::WindowEvent {
                            window_id: id,
                            event: event::WindowEvent::Touch(touch),
                        },
                        &self.window_target,
                    );
                }
            }
            // Relative pointer motion is a device event: the game reads it for the camera when the
            // pointer is grabbed, independent of the window.
            if let Some((dx, dy)) = events.mouse_motion {
                event_handler(
                    event::Event::DeviceEvent {
                        device_id: event::DeviceId::dummy(),
                        event: event::DeviceEvent::MouseMotion { delta: (dx, dy) },
                    },
                    &self.window_target,
                );
            }

            // Redraw every live window each frame. The game drives this with ControlFlow::Poll and
            // request_redraw(); its swapchain paces it to the panel.
            for id in &announced {
                event_handler(
                    event::Event::WindowEvent {
                        window_id: RootWindowId(*id),
                        event: event::WindowEvent::RedrawRequested,
                    },
                    &self.window_target,
                );
            }

            event_handler(event::Event::AboutToWait, &self.window_target);

            if self.window_target.p.exiting() {
                break;
            }

            let start = Instant::now();
            match self.window_target.p.control_flow() {
                ControlFlow::Poll => {
                    // No wait: a game drawing every frame is paced by its FIFO swapchain, whose
                    // present and acquire block on the compositor; waiting here as well would
                    // stretch every frame by up to a vsync.
                    start_cause = StartCause::Poll;
                }
                ControlFlow::Wait => {
                    // Wake on the next vsync, or early if a window asked for a redraw.
                    if self.window_target.p.redraw.take() {
                        start_cause = StartCause::WaitCancelled { start, requested_resume: None };
                    } else if vsync.wait(None) {
                        start_cause = StartCause::WaitCancelled { start, requested_resume: None };
                    } else {
                        std::thread::sleep(Duration::from_millis(16));
                        start_cause = StartCause::WaitCancelled { start, requested_resume: None };
                    }
                }
                ControlFlow::WaitUntil(instant) => {
                    let deadline = instant.checked_duration_since(start);
                    // Wake at the earlier of the deadline and the next vsync, so redraws stay
                    // paced and a short deadline (a save poll) still fires.
                    let Some(duration) = deadline else {
                        start_cause = StartCause::ResumeTimeReached {
                            start,
                            requested_resume: instant,
                        };
                        continue;
                    };
                    if self.window_target.p.redraw.take() {
                        start_cause = StartCause::WaitCancelled {
                            start,
                            requested_resume: Some(instant),
                        };
                    } else if vsync.open && vsync.wait(Some(duration)) {
                        // The vsync arrived before the deadline; the deadline may or may not
                        // have passed since.
                        start_cause = if instant <= Instant::now() {
                            StartCause::ResumeTimeReached { start, requested_resume: instant }
                        } else {
                            StartCause::WaitCancelled { start, requested_resume: Some(instant) }
                        };
                    } else {
                        // Either the wait timed out at the deadline (already waited), or there
                        // is no vsync source and we sleep to the deadline instead.
                        if !vsync.open {
                            std::thread::sleep(duration);
                        }
                        start_cause =
                            StartCause::ResumeTimeReached { start, requested_resume: instant };
                    }
                }
            }
        }

        event_handler(event::Event::LoopExiting, &self.window_target);

        Ok(())
    }

    pub fn window_target(&self) -> &event_loop::ActiveEventLoop {
        &self.window_target
    }

    pub fn create_proxy(&self) -> EventLoopProxy<T> {
        EventLoopProxy { user_events_sender: self.user_events_sender.clone() }
    }
}

pub struct EventLoopProxy<T: 'static> {
    user_events_sender: mpsc::Sender<T>,
}

impl<T> EventLoopProxy<T> {
    pub fn send_event(&self, event: T) -> Result<(), event_loop::EventLoopClosed<T>> {
        self.user_events_sender
            .send(event)
            .map_err(|mpsc::SendError(x)| event_loop::EventLoopClosed(x))?;
        Ok(())
    }
}

impl<T> Clone for EventLoopProxy<T> {
    fn clone(&self) -> Self {
        Self { user_events_sender: self.user_events_sender.clone() }
    }
}

impl<T> Unpin for EventLoopProxy<T> {}

pub struct ActiveEventLoop {
    control_flow: Cell<ControlFlow>,
    exit: Cell<bool>,
    pub(super) windows: WindowRegistry,
    pub(super) redraw: RedrawRequest,
    pub(super) input: Mutex<InputState>,
}

impl ActiveEventLoop {
    pub fn create_custom_cursor(&self, source: CustomCursorSource) -> RootCustomCursor {
        let _ = source.inner;
        RootCustomCursor { inner: super::PlatformCustomCursor }
    }

    pub fn primary_monitor(&self) -> Option<MonitorHandle> {
        Some(MonitorHandle)
    }

    pub fn available_monitors(&self) -> VecDeque<MonitorHandle> {
        let mut v = VecDeque::with_capacity(1);
        v.push_back(MonitorHandle);
        v
    }

    #[inline]
    pub fn listen_device_events(&self, _allowed: DeviceEvents) {}

    #[inline]
    pub fn system_theme(&self) -> Option<Theme> {
        None
    }

    #[cfg(feature = "rwh_06")]
    #[inline]
    pub fn raw_display_handle_rwh_06(
        &self,
    ) -> Result<rwh_06::RawDisplayHandle, rwh_06::HandleError> {
        Ok(rwh_06::RawDisplayHandle::Horizon(rwh_06::HorizonDisplayHandle::new()))
    }

    pub fn set_control_flow(&self, control_flow: ControlFlow) {
        self.control_flow.set(control_flow)
    }

    pub fn control_flow(&self) -> ControlFlow {
        self.control_flow.get()
    }

    pub(crate) fn exit(&self) {
        self.exit.set(true);
    }

    pub(crate) fn exiting(&self) -> bool {
        self.exit.get()
    }

    pub(crate) fn owned_display_handle(&self) -> OwnedDisplayHandle {
        OwnedDisplayHandle
    }

    /// Wakes the loop so it emits `RedrawRequested` without waiting for the next vsync.
    pub(crate) fn request_redraw(&self) {
        self.redraw.request();
    }
}

#[derive(Clone)]
pub(crate) struct OwnedDisplayHandle;

impl OwnedDisplayHandle {
    #[cfg(feature = "rwh_06")]
    #[inline]
    pub fn raw_display_handle_rwh_06(
        &self,
    ) -> Result<rwh_06::RawDisplayHandle, rwh_06::HandleError> {
        Ok(rwh_06::HorizonDisplayHandle::new().into())
    }
}
