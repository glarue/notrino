use std::panic::{catch_unwind, AssertUnwindSafe};
use std::process::ExitCode;
use std::time::Duration;

use notrino::instance::{self, Claim};
use notrino::update::place::{self, Placement};
use notrino::{app, appstate::AppState, logfile, platform, sandbox};
use notrino_core::config;

fn main() -> ExitCode {
    // A binary `cargo test` built runs on the shared crate's fakes (`test-support`): it never runs as the app.
    if let Some(why) = notrino_app::launch_refusal(notrino_app::TEST_SUPPORT) {
        eprintln!("notrino: {why}");
        std::process::exit(78);
    }
    // Helper mode: `notrino --ocr <png>` prints recognized text and exits, before any app state or UI starts.
    // (`SubprocessOcr` spawns `app_paths().exe --ocr`.)
    let mut args = std::env::args_os().skip(1);
    if args.next().is_some_and(|a| a == "--ocr") {
        // A bench build's helper runs only under the sandbox's env (a sandboxed app never starts it: the guard keeps
        // OCR off); any other build's runs as it always has.
        sandbox::enforce_helper(build());
        let code = match args.next() {
            Some(p) => match platform::in_process_recognizer().recognize_path(std::path::Path::new(&p)) {
                Ok(t) => {
                    use std::io::Write;
                    let _ = std::io::stdout().write_all(t.as_bytes());
                    0
                }
                Err(e) => {
                    eprintln!("{e:?}");
                    // The image itself can't be read: the app counts a try against it. Anything else is not its fault.
                    if matches!(e, platform::CaptureError::Failed(_)) { platform::OCR_UNREADABLE_EXIT } else { 1 }
                }
            },
            None => {
                eprintln!("usage: notrino --ocr <png>");
                1
            }
        };
        std::process::exit(code);
    }
    // First, before an update can swap the binary: relaunching, the OCR helper and the login item use these paths.
    platform::app_paths();
    // Before the log, the config migration or the instance lock touch anything: a run under `NOTRINO_SANDBOX` exits
    // here unless everything it would use is inside the sandbox (a release build exits on either variable, a bench
    // build on neither).
    sandbox::enforce(build());
    logfile::init(&logfile::default_dir());
    logfile::install_panic_hook();
    // Before anything reads the config home: without a config dir it would be the working directory.
    if config::try_home().is_none() {
        log::error!("the OS gives no config folder, so there is nowhere to keep settings");
        return fail("Nōtrino couldn't start", "Its settings folder can't be found · details are in the log");
    }
    // The config home `jot/` is copied to `Notrino/` once (until that works, `jot/` is used), before the instance lock
    // and anything else reads it: every config path after this is the one this launch keeps.
    if let Err(e) = config::migrate_home() {
        let home = config::home();
        log::warn!("settings not copied to {} yet ({e}); using {}", home.with_file_name(config::HOME).display(), home.display());
    }
    // Velopack's startup hook: it handles its install and update arguments and applies an update downloaded earlier.
    // It sits after the `--ocr` branch (the helper must never replace the app under the running Nōtrino) and before the
    // instance lock (applying exits this process, and the updater starts the new one), and applies only when no other
    // Nōtrino runs, this one runs where it can replace itself (outside a bundle, where it is), and no update is
    // recorded as failed or still to be settled. When it will apply, the record names the version first, as Restart
    // does, so an apply that fails is found out at the next launch and not tried again; a record that can't be written
    // applies nothing. A development build logs an error and goes on.
    let record_path = notrino::update::record::path();
    let rec = notrino::update::record::load(&record_path);
    let placement = platform::app_paths().bundle.as_deref().map_or(Placement::Writable, |b| place::classify(b, &place::MacProbe));
    let auto_apply = notrino::update::apply_at_launch(instance::held_elsewhere(&instance::lock_path()), &placement, &rec);
    let recorded = notrino::update::velo::note_launch_apply(&record_path, &rec, auto_apply, env!("CARGO_PKG_VERSION"));
    velopack::VelopackApp::build().set_auto_apply_on_startup(auto_apply && recorded).run();
    // One Nōtrino per user. A second launch hands off to the running one (which opens Settings, as opening it again
    // does) and exits; a relaunch waits for the old one to quit. Kept until `main` returns; the OS lets go on any exit.
    let relaunched = std::env::args_os().skip(1).any(|a| a == instance::RELAUNCHED_ARG);
    let wait = if relaunched { instance::RELAUNCH_WAIT } else { Duration::ZERO };
    let _lock = match instance::claim(&instance::lock_path(), wait, instance::pid_alive) {
        Claim::Owner(l) => Some(l),
        Claim::TookOver => {
            log::warn!("the instance lock is held, but its holder is gone; going on");
            None
        }
        Claim::Unlocked => {
            log::warn!("going on without the instance lock");
            None
        }
        Claim::Running(pid) if relaunched => {
            log::error!("the old Nōtrino ({}) didn't quit within {:?} of the relaunch", pid_text(pid), instance::RELAUNCH_WAIT);
            return fail("Nōtrino couldn't start", "Another Nōtrino is still running · quit it and open Nōtrino again");
        }
        Claim::Running(Some(pid)) => {
            match instance::hand_off(pid) {
                Ok(()) => log::info!("Nōtrino is already running (pid {pid}); handed off to it"),
                Err(e) => log::warn!("Nōtrino is already running (pid {pid}); couldn't hand off to it: {e}"),
            }
            return ExitCode::SUCCESS;
        }
        Claim::Running(None) => {
            log::info!("Nōtrino is already running (its pid is unknown); nothing handed off");
            return ExitCode::SUCCESS;
        }
    };
    // Right away, not once the windows exist: SIGUSR1's default ends the process, so a hand-off during the rest of the
    // launch must find the handler. (One that comes before the event loop exists opens nothing.)
    instance::listen(app::reopen_later);
    // A sandboxed run only (the guard passed: a debug or bench build): `SIGUSR2` shows the panel, as the tray's "New
    // note" does, for the smoke run. Never wired otherwise.
    if sandbox::trash_dir().is_some() {
        instance::listen_show(app::show_later);
    }
    // A panic in the launch or the run shows the same alert (the panic hook has logged it already).
    let st = match catch_unwind(AssertUnwindSafe(AppState::init)) {
        Ok(Ok(st)) => st,
        Ok(Err(e)) => {
            log::error!("{e}");
            return fail("Nōtrino couldn't start", &e.alert_text(notrino_core::places::home_dir().as_deref()));
        }
        Err(_) => return stopped(),
    };
    match catch_unwind(AssertUnwindSafe(|| app::run(st))) {
        Ok(Ok(())) => ExitCode::SUCCESS,
        Ok(Err(e)) => {
            log::error!("the windows couldn't be created: {e}");
            fail("Nōtrino couldn't start", "Its windows couldn't be created · details are in the log")
        }
        Err(_) => stopped(),
    }
}

/// What kind of build this is, for the sandbox guard: a bench build (the `bench` feature) runs only in a sandbox, a
/// release build never in one.
fn build() -> sandbox::Build {
    if cfg!(feature = "bench") {
        sandbox::Build::Bench
    } else if cfg!(debug_assertions) {
        sandbox::Build::Debug
    } else {
        sandbox::Build::Release
    }
}

/// The alert for a panic (policy 5).
fn stopped() -> ExitCode {
    fail("Nōtrino stopped", "Something went wrong · details are in the log")
}

/// `pid 42`, or `pid unknown`.
fn pid_text(pid: Option<u32>) -> String {
    pid.map_or_else(|| "pid unknown".into(), |p| format!("pid {p}"))
}

/// Shows the fatal alert; "Reveal log" shows the log folder before the app exits.
fn fail(title: &str, text: &str) -> ExitCode {
    if platform::fatal_alert(title, text) {
        if let Some(dir) = logfile::dir() {
            platform::reveal_now(dir);
        }
    }
    ExitCode::FAILURE
}
