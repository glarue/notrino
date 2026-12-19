//! Motion primitives, the edge-commit arbiter, the drawer settle and the tunable params file.
//! Pure data and small state machines: no Slint, no platform code, and no clock. All time is [`Ms`], passed in.
pub mod config;
pub mod drawer;
pub mod edge;
pub mod indicator;
pub mod prim;
pub mod record;
pub mod region;
pub mod scroll;
pub mod tune;

/// Milliseconds since an arbitrary origin (or a duration in ms).
pub type Ms = f64;

/// Milliseconds since the first call in this process: the clock the scroll monitor and the frame clock share.
pub fn now_ms() -> Ms {
    use std::sync::OnceLock;
    use std::time::Instant;
    static T0: OnceLock<Instant> = OnceLock::new();
    T0.get_or_init(Instant::now).elapsed().as_secs_f64() * 1000.0
}
