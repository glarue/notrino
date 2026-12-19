//! Launch at login. A bundled Nōtrino.app registers itself with the Login Items API (`SMAppService`); a bare binary
//! (`cargo run`) writes a LaunchAgent plist instead, which launchd loads at the next login. Nothing calls `launchctl`,
//! so turning it on starts nothing now. macOS only; elsewhere the item is unavailable.
use std::path::{Path, PathBuf};

/// What the OS says about launching Nōtrino at login.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoginState {
    On,
    Off,
    /// Registered, but the user has to allow it in System Settings › General › Login Items.
    NeedsApproval,
    /// Launch at login can't work here; the text says why.
    Unavailable(String),
}

/// The OS side of Launch at login (`MainApp` or `LaunchAgent` in the app, `FakeLogin` in tests).
pub trait LoginItem {
    fn state(&self) -> LoginState;
    fn set(&self, on: bool) -> Result<(), String>;
}

/// The LaunchAgent's label, and its file name without `.plist`.
pub const AGENT_LABEL: &str = "dev.notrino.login";

/// Why launch at login can't work here (off macOS, or with no home folder for the LaunchAgent).
pub const NOT_AVAILABLE: &str = "Not available on this system";

/// The row's note when the OS refused a change (the OS's error is logged, never shown).
pub const SET_FAILED: &str = "Launch at login couldn't be changed · see the log";

/// A LaunchAgent plist at `dir/<label>.plist` that runs `exe` at login. It is on exactly when the file exists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaunchAgent {
    pub dir: PathBuf,
    pub label: String,
    pub exe: PathBuf,
}

impl LaunchAgent {
    pub fn path(&self) -> PathBuf {
        self.dir.join(format!("{}.plist", self.label))
    }
}

impl LoginItem for LaunchAgent {
    fn state(&self) -> LoginState {
        if self.path().exists() {
            LoginState::On
        } else {
            LoginState::Off
        }
    }

    fn set(&self, on: bool) -> Result<(), String> {
        let path = self.path();
        if on {
            std::fs::create_dir_all(&self.dir).map_err(at(&self.dir))?;
            notrino_core::fsutil::atomic_write(&path, agent_plist(&self.label, &self.exe).as_bytes()).map_err(at(&path))
        } else {
            match std::fs::remove_file(&path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(at(&path)(e)),
                _ => Ok(()),
            }
        }
    }
}

/// An I/O error with the path it was about, for the log.
fn at(p: &Path) -> impl Fn(std::io::Error) -> String + '_ {
    move |e| format!("{}: {e}", p.display())
}

/// A LaunchAgent plist (Apple's plist 1.0 XML, tab-indented) that runs `exe` once at login, in the user's GUI session.
pub fn agent_plist(label: &str, exe: &Path) -> String {
    let (label, exe) = (xml_escape(label), xml_escape(&exe.to_string_lossy()));
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">
<plist version=\"1.0\">
<dict>
\t<key>Label</key>
\t<string>{label}</string>
\t<key>ProgramArguments</key>
\t<array>
\t\t<string>{exe}</string>
\t</array>
\t<key>RunAtLoad</key>
\t<true/>
\t<key>ProcessType</key>
\t<string>Interactive</string>
\t<key>LimitLoadToSessionType</key>
\t<string>Aqua</string>
</dict>
</plist>
"
    )
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// Which login item a binary uses.
#[derive(Debug, PartialEq, Eq)]
pub enum Backend {
    /// The Login Items API, for the bundle the binary runs from.
    MainApp,
    /// A LaunchAgent, for a binary outside a bundle.
    Agent(LaunchAgent),
}

/// `MainApp` when `exe` is a bundle's binary, otherwise a LaunchAgent in `agents_dir` that runs `exe`.
pub fn choose(exe: &Path, agents_dir: &Path) -> Backend {
    match super::bundle_of(exe) {
        Some(_) => Backend::MainApp,
        None => Backend::Agent(LaunchAgent { dir: agents_dir.into(), label: AGENT_LABEL.into(), exe: exe.into() }),
    }
}

/// An `SMAppServiceStatus` as a state: Enabled is on, RequiresApproval needs approval, and NotRegistered, NotFound or
/// anything else is off.
pub fn status_state(raw: isize) -> LoginState {
    match raw {
        1 => LoginState::On,
        2 => LoginState::NeedsApproval,
        _ => LoginState::Off,
    }
}

/// The running bundle as a login item, through `SMAppService.mainAppService` (macOS 13+). Never constructed in tests.
#[cfg(target_os = "macos")]
pub struct MainApp;

#[cfg(target_os = "macos")]
impl LoginItem for MainApp {
    fn state(&self) -> LoginState {
        use objc2_service_management::SMAppService;
        // SAFETY: a class getter and a plain getter on the live service it returns; no arguments.
        status_state(unsafe { SMAppService::mainAppService().status() }.0)
    }

    fn set(&self, on: bool) -> Result<(), String> {
        use objc2_service_management::SMAppService;
        // SAFETY: a class getter, then (un)register on the live service it returns; the error out-pointer is handled
        // by objc2 and comes back as `Err`.
        let done = unsafe {
            let service = SMAppService::mainAppService();
            if on {
                service.registerAndReturnError()
            } else {
                service.unregisterAndReturnError()
            }
        };
        done.map_err(|e| e.localizedDescription().to_string())
    }
}

/// A login item that can't work here; `set` fails with the reason.
struct Unavailable(String);

impl LoginItem for Unavailable {
    fn state(&self) -> LoginState {
        LoginState::Unavailable(self.0.clone())
    }

    fn set(&self, _on: bool) -> Result<(), String> {
        Err(self.0.clone())
    }
}

/// The real login item, called only from `run`. macOS: the Login Items API from a bundle, otherwise a LaunchAgent in
/// `~/Library/LaunchAgents` (unavailable, with the reason, if the binary or home folder can't be found). Elsewhere:
/// unavailable.
pub fn system() -> Box<dyn LoginItem> {
    #[cfg(target_os = "macos")]
    {
        let exe = &super::app_paths().exe;
        if exe.as_os_str().is_empty() {
            log::warn!("launch at login: the app's path is unknown");
            return Box::new(Unavailable("Launch at login isn't available · see the log".into()));
        }
        let Some(home) = notrino_core::places::home_dir() else {
            return Box::new(Unavailable(NOT_AVAILABLE.into()));
        };
        match choose(exe, &home.join("Library/LaunchAgents")) {
            Backend::MainApp => Box::new(MainApp),
            Backend::Agent(agent) => Box::new(agent),
        }
    }
    #[cfg(not(target_os = "macos"))]
    Box::new(Unavailable(NOT_AVAILABLE.into()))
}

#[cfg(any(test, feature = "test-support"))]
pub mod fakes {
    use super::*;
    use std::{
        cell::{Cell, RefCell},
        rc::Rc,
    };

    /// A login item held in memory, starting `Off`: `set` turns the shared state on or off, or fails with `fail`,
    /// leaving the state `fail_to` when that is set (macOS fails a registration the user turned off in Login Items and
    /// then waits for their approval).
    pub struct FakeLogin {
        state: Rc<RefCell<LoginState>>,
        pub fail: Option<String>,
        pub fail_to: Option<LoginState>,
        /// How many times `state` was asked.
        pub reads: Rc<Cell<usize>>,
    }

    impl FakeLogin {
        pub fn new() -> (FakeLogin, Rc<RefCell<LoginState>>) {
            let state = Rc::new(RefCell::new(LoginState::Off));
            (FakeLogin { state: state.clone(), fail: None, fail_to: None, reads: Rc::new(Cell::new(0)) }, state)
        }
    }

    impl LoginItem for FakeLogin {
        fn state(&self) -> LoginState {
            self.reads.set(self.reads.get() + 1);
            self.state.borrow().clone()
        }

        fn set(&self, on: bool) -> Result<(), String> {
            if let Some(why) = &self.fail {
                if let Some(s) = &self.fail_to {
                    *self.state.borrow_mut() = s.clone();
                }
                return Err(why.clone());
            }
            *self.state.borrow_mut() = if on { LoginState::On } else { LoginState::Off };
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn the_agent_plist_runs_the_binary_at_login() {
        let p = agent_plist("dev.notrino.login", Path::new("/Users/a b/Nōtes & <x>/notrino"));
        assert!(p.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\""), "{p}");
        assert!(p.contains("<key>Label</key>\n\t<string>dev.notrino.login</string>"), "{p}");
        assert!(p.contains("<key>ProgramArguments</key>\n\t<array>\n\t\t<string>/Users/a b/Nōtes &amp; &lt;x&gt;/notrino</string>\n\t</array>"), "{p}");
        assert!(p.contains("<key>RunAtLoad</key>\n\t<true/>") && p.contains("<string>Interactive</string>") && p.contains("<string>Aqua</string>"), "{p}");
    }

    #[test]
    fn an_agent_turns_on_and_off_in_its_folder() {
        let d = tempfile::tempdir().unwrap();
        let a = LaunchAgent { dir: d.path().join("LaunchAgents"), label: AGENT_LABEL.into(), exe: "/x/notrino".into() };
        assert_eq!(a.path(), d.path().join("LaunchAgents/dev.notrino.login.plist"));
        assert_eq!(a.state(), LoginState::Off);
        a.set(true).unwrap();
        a.set(true).unwrap();
        assert_eq!(a.state(), LoginState::On);
        assert_eq!(std::fs::read_to_string(a.path()).unwrap(), agent_plist(AGENT_LABEL, Path::new("/x/notrino")));
        a.set(false).unwrap();
        a.set(false).unwrap();
        assert_eq!(a.state(), LoginState::Off);
    }

    #[test]
    fn an_unwritable_agents_folder_is_an_error() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("f"), "").unwrap();
        let a = LaunchAgent { dir: d.path().join("f/LaunchAgents"), label: AGENT_LABEL.into(), exe: "/x/notrino".into() };
        assert!(a.set(true).is_err());
        assert_eq!(a.state(), LoginState::Off);
    }

    #[test]
    fn a_bundle_uses_the_login_items_api_and_a_bare_binary_an_agent() {
        let agents = Path::new("/h/LaunchAgents");
        assert_eq!(choose(Path::new("/A/Nōtrino.app/Contents/MacOS/notrino"), agents), Backend::MainApp);
        assert_eq!(
            choose(Path::new("/c/target/debug/notrino"), agents),
            Backend::Agent(LaunchAgent { dir: agents.into(), label: AGENT_LABEL.into(), exe: "/c/target/debug/notrino".into() })
        );
    }

    #[test]
    fn the_fake_login_starts_off_and_refuses_when_told() {
        let (mut fake, state) = fakes::FakeLogin::new();
        assert_eq!(fake.state(), LoginState::Off);
        fake.set(true).unwrap();
        assert_eq!((fake.state(), state.borrow().clone()), (LoginState::On, LoginState::On));
        fake.fail = Some("Operation not permitted".into());
        assert_eq!(fake.set(false), Err("Operation not permitted".into()));
        assert_eq!(*state.borrow(), LoginState::On);
    }

    #[test]
    fn the_service_status_maps_to_a_state() {
        assert_eq!(
            [0, 1, 2, 3, 9].map(status_state),
            [LoginState::Off, LoginState::On, LoginState::NeedsApproval, LoginState::Off, LoginState::Off]
        );
    }
}
