//! macOS scroll phases, haptics and Reduce Motion. The NSEvent monitor is the only place the finger and
//! momentum phases are visible (Slint drops them). Main thread only. Ported from the motion spike.
use std::ptr::NonNull;

use objc2::rc::Retained;
use objc2::{MainThreadMarker, Message};
use objc2_app_kit::{
    NSEvent, NSEventMask, NSEventModifierFlags, NSHapticFeedbackManager, NSHapticFeedbackPattern, NSHapticFeedbackPerformanceTime,
    NSHapticFeedbackPerformer, NSWindow, NSWorkspace,
};

use crate::motion::scroll::{Phase, ScrollEv};

/// `NSEventPhase` bits: Began 1, Stationary 2, Changed 4, Ended 8, Cancelled 16, MayBegin 32.
pub fn map_phase(p: usize) -> Phase {
    if p & 1 != 0 {
        Phase::Began
    } else if p & 32 != 0 {
        Phase::MayBegin
    } else if p & 16 != 0 {
        Phase::Cancelled
    } else if p & 8 != 0 {
        Phase::Ended
    } else if p & (2 | 4) != 0 {
        Phase::Changed
    } else {
        Phase::None
    }
}

/// Local scroll-wheel monitor on `win`. `f` returns true to swallow the event. Events for other windows,
/// or while `win` is hidden, pass through untouched. Lives for the process; call once.
pub fn install_scroll_monitor(win: &NSWindow, f: impl FnMut(ScrollEv) -> bool + 'static) {
    let f = std::cell::RefCell::new(f);
    let win: Retained<NSWindow> = win.retain();
    let blk = block2::RcBlock::new(move |ev: NonNull<NSEvent>| -> *mut NSEvent {
        // SAFETY: AppKit passes a live event for the duration of the callback.
        let e = unsafe { ev.as_ref() };
        let Some(mtm) = MainThreadMarker::new() else { return ev.as_ptr() };
        let ours = e.window(mtm).is_some_and(|w| std::ptr::eq(&*w as *const NSWindow, &*win as *const NSWindow));
        if !ours || !win.isVisible() {
            return ev.as_ptr();
        }
        let sev = ScrollEv {
            t: crate::motion::now_ms(),
            dy: e.scrollingDeltaY(),
            phase: map_phase(e.phase().0),
            mom: map_phase(e.momentumPhase().0),
            precise: e.hasPreciseScrollingDeltas(),
            alt: e.modifierFlags().contains(NSEventModifierFlags::Option),
        };
        // A re-entrant event (the handler itself pumping the run loop) passes through.
        let swallowed = f.try_borrow_mut().is_ok_and(|mut f| f(sev));
        if swallowed {
            std::ptr::null_mut()
        } else {
            ev.as_ptr()
        }
    });
    // SAFETY: the block is retained for the process lifetime (leaked below) and runs on the main thread.
    let mon = unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(NSEventMask::ScrollWheel, &blk) };
    std::mem::forget((mon, blk));
}

/// A trackpad "alignment" tick (the armed-edge click).
pub fn haptic_tick() {
    let p = NSHapticFeedbackManager::defaultPerformer();
    p.performFeedbackPattern_performanceTime(NSHapticFeedbackPattern::Alignment, NSHapticFeedbackPerformanceTime::Now);
}

/// System Reduce Motion preference.
pub fn reduce_motion() -> bool {
    NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phase_bits_map() {
        assert_eq!(map_phase(0), Phase::None);
        assert_eq!(map_phase(1), Phase::Began);
        assert_eq!(map_phase(2), Phase::Changed);
        assert_eq!(map_phase(4), Phase::Changed);
        assert_eq!(map_phase(8), Phase::Ended);
        assert_eq!(map_phase(16), Phase::Cancelled);
        assert_eq!(map_phase(32), Phase::MayBegin);
    }
}
