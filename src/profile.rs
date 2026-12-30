// Optional Tracy profiling, built with `cargo build --release --features tracy`.
// Needs a Tracy 0.13 viewer.

// Must run before any zone, which panics without a client
pub fn start() {
    #[cfg(feature = "tracy")]
    tracy_client::Client::start();
}

macro_rules! plot {
    ($name:literal, $value:expr) => {{
        #[cfg(feature = "tracy")]
        tracy_client::plot!($name, $value as f64);
        #[cfg(not(feature = "tracy"))]
        let _ = $value;
    }};
}
pub(crate) use plot;
