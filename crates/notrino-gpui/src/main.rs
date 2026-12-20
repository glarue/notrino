use std::process::ExitCode;

fn main() -> ExitCode {
    // A binary `cargo test` built runs on the shared crate's fakes (`test-support`): it never runs as the app.
    if let Some(why) = notrino_app::launch_refusal(notrino_app::TEST_SUPPORT) {
        eprintln!("notrino-gpui: {why}");
        std::process::exit(78);
    }
    eprintln!("notrino-gpui: the app shell isn't built yet");
    std::process::exit(78);
}
