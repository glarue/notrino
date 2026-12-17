fn main() {
    // As crates/notrino/build.rs: the default style (the panel uses no std-widgets anyway).
    let cfg = slint_build::CompilerConfiguration::new().with_debug_info(false);
    slint_build::compile_with_config("ui/panel.slint", cfg).unwrap();
}
