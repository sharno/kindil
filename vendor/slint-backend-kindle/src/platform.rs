use std::os::fd::AsRawFd;
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use slint::Rgb8Pixel;
use panel_rotation::{Rotation, Size};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{EventLoopProxy, Platform, PlatformError, WindowAdapter};

use crate::framebuffer::{Framebuffer, Pass};
use crate::power::{arm_wakealarm, find_wakealarm, suspend_to_mem};
use crate::touch::{TouchInput, has_accelerometer};
use crate::wakeup::{self, KindleEventLoopProxy, Queue, Wakeup};
use crate::{OnWakeCallback, WakeSchedule, load_rotation};

// Animations get redrawn at most ~30 fps. E-ink can't keep up with anything
// faster, so quicker wakes would just waste battery.
const ANIMATION_FRAME: Duration = Duration::from_millis(33);

pub(crate) struct KindlePlatform {
    pub(crate) window: Rc<MinimalSoftwareWindow>,
    start: Instant,
    queue: Queue,
    wakeup: Wakeup,
    quit_flag: Arc<AtomicBool>,
    pub(crate) wake_schedule: Arc<Mutex<Option<WakeSchedule>>>,
    pub(crate) on_wake: OnWakeCallback,
    black_and_white: Arc<AtomicBool>,
    rotation: Arc<AtomicU8>,
    full_refresh: Arc<AtomicBool>,
    touches: Arc<AtomicU64>,
    motion: Arc<AtomicBool>,
    frames: Arc<AtomicU64>,
}

/// A panel rectangle in physical pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Area {
    origin: slint::PhysicalPosition,
    size: slint::PhysicalSize,
}

impl Area {
    fn union(self, other: Area) -> Area {
        let left = self.origin.x.min(other.origin.x);
        let top = self.origin.y.min(other.origin.y);
        let right = (self.origin.x + self.size.width as i32)
            .max(other.origin.x + other.size.width as i32);
        let bottom = (self.origin.y + self.size.height as i32)
            .max(other.origin.y + other.size.height as i32);
        Area {
            origin: slint::PhysicalPosition::new(left, top),
            size: slint::PhysicalSize::new((right - left) as u32, (bottom - top) as u32),
        }
    }

    fn is_empty(self) -> bool {
        self.size.width == 0 || self.size.height == 0
    }
}

/// Fast frames between two fast cleans of the moved area: enough to keep
/// the motion fluid, few enough that ghosts don't build up during a long drag.
const FAST_CLEAN_EVERY: u16 = 8;

/// Whether content is moving under a finger, where the fast frames landed,
/// and how many there were since the last clean. kindil patch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Motion {
    Still,
    Moving { drawn: Option<Area>, fast: u16 },
}

/// What kind of frame the panel is about to get. kindil patch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Frame {
    /// Content is moving: black and white with the fast A2 waveform, one
    /// update at a time so frames never pile up into a smear.
    Motion,
    /// Still moving, and the fast frames have left ghosts: drive every pixel
    /// of the moved area once, still in fast black and white.
    FastClean(Area),
    /// Motion just ended: a hard grayscale clean of the moved area.
    Settle(Area),
    Still,
}

impl Frame {
    fn is_motion(self) -> bool {
        match self {
            Frame::Motion | Frame::FastClean(_) => true,
            Frame::Settle(_) | Frame::Still => false,
        }
    }
}

impl Motion {
    fn frame(self, moving: bool) -> Frame {
        match (self, moving) {
            (
                Motion::Moving {
                    drawn: Some(area),
                    fast,
                },
                true,
            ) if fast >= FAST_CLEAN_EVERY => Frame::FastClean(area),
            (_, true) => Frame::Motion,
            (Motion::Moving { drawn: Some(area), .. }, false) => Frame::Settle(area),
            (Motion::Moving { drawn: None, .. } | Motion::Still, false) => Frame::Still,
        }
    }

    /// After a frame: motion accumulates the area drawn and counts the fast
    /// frames since the last clean.
    fn after(self, frame: Frame, drawn: Option<Area>) -> Motion {
        let (before, fast) = match self {
            Motion::Still => (None, 0),
            Motion::Moving { drawn, fast } => (drawn, fast),
        };
        let drawn_so_far = match (before, drawn) {
            (Some(a), Some(b)) => Some(a.union(b)),
            (a, b) => a.or(b),
        };
        match frame {
            Frame::Motion => Motion::Moving {
                drawn: drawn_so_far,
                fast: fast + u16::from(drawn.is_some()),
            },
            Frame::FastClean(_) => Motion::Moving {
                drawn: drawn_so_far,
                fast: 0,
            },
            Frame::Settle(_) | Frame::Still => Motion::Still,
        }
    }
}

impl KindlePlatform {
    pub(crate) fn new(
        wake_schedule: Arc<Mutex<Option<WakeSchedule>>>,
        on_wake: OnWakeCallback,
        black_and_white: Arc<AtomicBool>,
        rotation: Arc<AtomicU8>,
        full_refresh: Arc<AtomicBool>,
        touches: Arc<AtomicU64>,
        motion: Arc<AtomicBool>,
        frames: Arc<AtomicU64>,
    ) -> std::io::Result<Self> {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
        let wakeup = wakeup::make_wakeup()?;
        Ok(Self {
            window,
            start: Instant::now(),
            queue: Arc::new(Mutex::new(Vec::new())),
            wakeup,
            quit_flag: Arc::new(AtomicBool::new(false)),
            wake_schedule,
            on_wake,
            black_and_white,
            rotation,
            full_refresh,
            touches,
            motion,
            frames,
        })
    }

    /// Suspend the device to RAM once it's been idle for `stay_awake` with no
    /// pending work, then arm the wakealarm to bring it back. Returns `true`
    /// if a suspend cycle ran (the caller should restart the event loop).
    fn suspend_if_idle(
        &self,
        frame_buffer: &Framebuffer,
        wakealarm: Option<&Path>,
        last_interaction: &mut Instant,
    ) -> bool {
        let (Some(schedule), Some(wakealarm_path)) = (
            *self.wake_schedule.lock().expect("wake schedule poisoned"),
            wakealarm,
        ) else {
            return false;
        };

        // Pending Slint timers don't block suspend: they'll just fire on
        // resume (a 1 Hz clock timer would otherwise pin the device awake).
        let nothing_pending = !self.window.has_active_animations()
            && self
                .queue
                .lock()
                .expect("event loop closure queue poisoned")
                .is_empty();
        if last_interaction.elapsed() < schedule.stay_awake || !nothing_pending {
            return false;
        }

        frame_buffer.wait_for_update_complete();

        // If arming fails we still suspend, sleeping to save battery is better than
        // staying awake.
        if let Err(e) = arm_wakealarm(wakealarm_path, schedule.wake_interval) {
            log::error!(
                "failed to arm RTC wakealarm: {e}; device may only wake on user input this cycle"
            );
        }
        if let Err(e) = suspend_to_mem() {
            log::error!("suspend-to-RAM failed: {e}");
        }

        // Start a fresh stay_awake window so the consumer's app
        // gets at least that long to react.
        *last_interaction = Instant::now();
        // Fire the consumer's on-wake callback (if any) before any rendering
        // this cycle, so e.g. an HTTP poll runs before the next draw shows
        // stale data.
        if let Some(callback) = self.on_wake.borrow_mut().as_mut() {
            callback();
        }
        true
    }
}

impl Platform for KindlePlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.window.clone())
    }

    fn duration_since_start(&self) -> Duration {
        self.start.elapsed()
    }

    fn new_event_loop_proxy(&self) -> Option<Box<dyn EventLoopProxy>> {
        Some(Box::new(KindleEventLoopProxy {
            queue: self.queue.clone(),
            write_fd: self.wakeup.write.clone(),
            quit_flag: self.quit_flag.clone(),
        }))
    }

    fn run_event_loop(&self) -> Result<(), PlatformError> {
        let mut frame_buffer = Framebuffer::open()
            .map_err(|e| PlatformError::Other(format!("failed to open /dev/fb0: {e}")))?;

        let mut touch_input = TouchInput::open(frame_buffer.width, frame_buffer.height)
            .map_err(|e| PlatformError::Other(format!("failed to open touch input: {e}")))?;

        frame_buffer.fill(0xff);
        frame_buffer.refresh_full();

        let width = frame_buffer.width as usize;
        let mut rgb_buffer = vec![Rgb8Pixel::default(); width * frame_buffer.height as usize];
        let mut gray_buffer = vec![0u8; width];

        let render_offset = launch_render_offset();
        let add_launch_offset = |app_rotation: Rotation| app_rotation.then(render_offset);
        // A quarter turn swaps the window's sides: landscape.
        let panel = Size {
            width: frame_buffer.width,
            height: frame_buffer.height,
        };
        let window_size = |app_rotation: Rotation| {
            let size = add_launch_offset(app_rotation).window(panel);
            slint::PhysicalSize::new(size.width, size.height)
        };
        let mut applied_rotation = load_rotation(&self.rotation);
        self.window.set_size(window_size(applied_rotation));

        let wakeup_read_fd = self.wakeup.read.as_raw_fd();

        // Wakealarm path is probed once. If the device doesn't expose one
        // (e.g. running on a dev host), the suspend cycle stays disabled even
        // if a schedule is configured.
        let wakealarm = find_wakealarm().ok();
        let mut last_interaction = Instant::now();
        let mut motion = Motion::Still;

        loop {
            // A suspend cycle restarts the loop with a fresh stay-awake window.
            if self.suspend_if_idle(&frame_buffer, wakealarm.as_deref(), &mut last_interaction) {
                continue;
            }

            // Wait for touch event or wakeup from application thread.
            // -1 means "wait forever," which lets the CPU go to sleep.
            let timeout_ms: libc::c_int = match (
                self.window.has_active_animations(),
                slint::platform::duration_until_next_timer_update(),
            ) {
                (true, Some(d)) => duration_to_ms(d.min(ANIMATION_FRAME)),
                (true, None) => duration_to_ms(ANIMATION_FRAME),
                (false, Some(d)) => duration_to_ms(d),
                (false, None) => -1,
            };

            // [0] - touch events file descriptor
            // [1] - wakeup pipe for userland application threads
            let mut file_descriptors = [
                libc::pollfd {
                    fd: touch_input.fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: wakeup_read_fd,
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];

            // Block until an fd has activity or the timeout expires.
            // Retry on EINTR, bail on any other error.
            // SAFETY: fds is a valid 2-element array while poll runs.
            let poll_result = unsafe {
                libc::poll(
                    file_descriptors.as_mut_ptr(),
                    file_descriptors.len() as libc::nfds_t,
                    timeout_ms,
                )
            };
            if poll_result < 0 {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                return Err(PlatformError::Other(format!("poll failed: {err}")));
            }

            // Bail if either file descriptor has died to avoid waiting forever on input
            let err_bits = libc::POLLERR | libc::POLLHUP | libc::POLLNVAL;
            if (file_descriptors[0].revents | file_descriptors[1].revents) & err_bits != 0 {
                return Err(PlatformError::Other(format!(
                    "poll: input fd died (touch revents={:#x}, wakeup revents={:#x})",
                    file_descriptors[0].revents, file_descriptors[1].revents
                )));
            }

            // Empty the pipe before running closures so any new wakeup that arrives
            // while a closure runs still triggers another loop iteration.
            if file_descriptors[1].revents & libc::POLLIN != 0 {
                wakeup::drain(&self.wakeup.read);
                let pending: Vec<_> = self
                    .queue
                    .lock()
                    .expect("event loop closure queue poisoned")
                    .drain(..)
                    .collect();
                for c in pending {
                    c();
                }
            }

            // Check early for quit before doing more work
            if self.quit_flag.load(Ordering::SeqCst) {
                break;
            }

            // Touch activity counts as user interaction, so it resets the
            // suspend countdown
            if file_descriptors[0].revents & libc::POLLIN != 0 {
                last_interaction = Instant::now();
                self.touches.fetch_add(1, Ordering::Relaxed);
            }

            touch_input.poll(&self.window, applied_rotation);
            slint::platform::update_timers_and_animations();

            let moving = self.motion.load(Ordering::Relaxed);
            let frame = motion.frame(moving);
            match frame {
                Frame::Settle(_) | Frame::FastClean(_) => self.window.request_redraw(),
                Frame::Motion | Frame::Still => {}
            }
            let mut drawn = None;
            let black_and_white =
                self.black_and_white.load(Ordering::Relaxed) || frame.is_motion();

            let app_rotation = load_rotation(&self.rotation);
            let rotation_changed = app_rotation != applied_rotation;
            if rotation_changed {
                applied_rotation = app_rotation;
                self.window.set_size(window_size(app_rotation));
                self.window.request_redraw();
            }
            self.window.draw_if_needed(|renderer| {
                // The renderer turns the window as it draws, so `dirty` is
                // already the panel's rectangle (a header strip in
                // landscape is a column of the panel), and updates stay
                // partial. Not the EPDC's own rotate: kindil's
                // docs/HOW-IT-WORKS.md, Screen orientation, says why.
                renderer.set_rendering_rotation(add_launch_offset(applied_rotation).rendering());
                // Settling repaints everything: A2 frames left black-and-white
                // pixels wherever the content moved.
                if rotation_changed || matches!(frame, Frame::Settle(_)) {
                    renderer.set_repaint_buffer_type(RepaintBufferType::NewBuffer);
                    renderer.set_repaint_buffer_type(RepaintBufferType::ReusedBuffer);
                }
                if frame.is_motion() {
                    // Don't write pixels the panel is still driving.
                    frame_buffer.wait_for_update_complete();
                }
                let dirty = renderer.render(&mut rgb_buffer, width);
                let origin = dirty.bounding_box_origin();
                let size = dirty.bounding_box_size();
                let dirty = Area { origin, size };
                drawn = Some(dirty).filter(|area| !area.is_empty());
                let (x0, y0) = (origin.x as usize, origin.y as usize);
                let (w, h) = (size.width as usize, size.height as usize);

                let gray = &mut gray_buffer[..w];
                for row in 0..h {
                    let start = (y0 + row) * width + x0;
                    let rgb = &rgb_buffer[start..start + w];
                    for (g, p) in gray.iter_mut().zip(rgb.iter()) {
                        let value =
                            ((77 * p.r as u32 + 150 * p.g as u32 + 29 * p.b as u32) >> 8) as u8;
                        // Black-and-white mode forces pure black/white based on threshold
                        *g = if black_and_white {
                            if value < 128 { 0x00 } else { 0xff }
                        } else {
                            value
                        };
                    }
                    frame_buffer.write_line(y0 + row, x0..x0 + w, gray);
                }

                // A rotation change rewrites every pixel so we refresh the whole panel
                // so no ghost of the old orientation survives.
                let full = self.full_refresh.swap(false, Ordering::Relaxed);
                if rotation_changed || full {
                    frame_buffer.refresh_full();
                } else {
                    // Settling renders the whole window but cleans only
                    // where the fast frames went, so the rest doesn't flash.
                    let (area, pass) = match frame {
                        Frame::Motion => (dirty, Pass::Fast),
                        Frame::FastClean(moved) => {
                            (drawn.map_or(moved, |d| moved.union(d)), Pass::FastClean)
                        }
                        Frame::Settle(moved) => (moved, Pass::Clean),
                        Frame::Still => (dirty, Pass::Auto),
                    };
                    frame_buffer.refresh_region(area.origin, area.size, pass);
                }
                // Counted once the frame is with the panel (or had nothing
                // to send): an app can wait for the frame after a change.
                self.frames.fetch_add(1, Ordering::Release);
            });
            motion = motion.after(frame, drawn);
        }

        Ok(())
    }
}

fn duration_to_ms(d: Duration) -> libc::c_int {
    // Round up to at least 1 ms. A timeout of 0 makes poll skip the wait
    // entirely, which would spin the CPU if a tiny timer kept re-firing.
    d.as_millis().clamp(1, libc::c_int::MAX as u128) as libc::c_int
}

/// Devices with an accelerometer let the framework flip its UI 180° when
/// held the other way up. Touch input then already arrives flipped, but the
/// framebuffer does not, so rendering has to compensate by whatever the
/// framework thinks is up when the app starts. 
fn launch_render_offset() -> Rotation {
    let flipped = has_accelerometer()
        && std::process::Command::new("lipc-get-prop")
            .args(["com.lab126.winmgr", "accelerometer"])
            .output()
            .is_ok_and(|out| out.status.success() && out.stdout.trim_ascii() == b"D");
    if flipped {
        Rotation::HalfTurn
    } else {
        Rotation::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area(x: i32, y: i32, w: u32, h: u32) -> Area {
        Area {
            origin: slint::PhysicalPosition::new(x, y),
            size: slint::PhysicalSize::new(w, h),
        }
    }

    /// Runs frames through the motion state: each is (moving, drawn area).
    fn run(frames: &[(bool, Option<Area>)]) -> (Motion, Vec<Frame>) {
        frames
            .iter()
            .fold((Motion::Still, Vec::new()), |(motion, mut seen), &(moving, drawn)| {
                let frame = motion.frame(moving);
                seen.push(frame);
                (motion.after(frame, drawn), seen)
            })
    }

    #[test]
    fn motion_cleans_up_only_where_fast_frames_landed() {
        let (motion, frames) = run(&[
            (true, Some(area(0, 100, 10, 10))),
            (true, None),
            (true, Some(area(5, 300, 20, 10))),
            (false, None),
        ]);
        assert_eq!(
            frames,
            [
                Frame::Motion,
                Frame::Motion,
                Frame::Motion,
                Frame::Settle(area(0, 100, 25, 210))
            ]
        );
        assert_eq!(motion, Motion::Still);
    }

    #[test]
    fn long_drags_get_a_fast_clean_every_few_frames() {
        let step = (true, Some(area(0, 0, 10, 10)));
        let (_, frames) = run(&[step; 2 * FAST_CLEAN_EVERY as usize + 2]);
        let cleans: Vec<usize> = frames
            .iter()
            .enumerate()
            .filter(|(_, f)| matches!(f, Frame::FastClean(_)))
            .map(|(i, _)| i)
            .collect();
        let every = FAST_CLEAN_EVERY as usize;
        assert_eq!(cleans, [every, 2 * every + 1]);
    }

    #[test]
    fn motion_without_frames_needs_no_clean_up() {
        assert_eq!(run(&[(true, None), (false, None)]).1[1], Frame::Still);
        assert_eq!(Motion::Still.frame(false), Frame::Still);
    }
}
