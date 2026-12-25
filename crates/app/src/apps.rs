//! Finds, opens and names other apps.

use std::sync::mpsc;
use std::time::Duration;

use block2::RcBlock;
use objc2_app_kit::{
    NSApplicationActivationPolicy, NSRunningApplication, NSWorkspace, NSWorkspaceOpenConfiguration,
};
use objc2_foundation::{NSError, NSString, NSURL};

const LAUNCH_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct App {
    pub pid: i32,
    pub name: String,
}

impl App {
    fn new(app: &NSRunningApplication) -> Self {
        let pid = match app.processIdentifier() {
            // macOS loses track of an app that updated itself while it ran, as Discord does.
            pid if pid <= 0 => pid_by_executable(app).unwrap_or(pid),
            pid => pid,
        };
        Self {
            pid,
            name: app
                .localizedName()
                .map_or_else(|| "an unnamed app".into(), |name| name.to_string()),
        }
    }
}

/// Finds the process that runs the app's main program, wherever that now lies.
fn pid_by_executable(app: &NSRunningApplication) -> Option<i32> {
    let program = app.executableURL()?.lastPathComponent()?.to_string();
    let ending = format!("/{program}.app/Contents/MacOS/{program}");
    let mut pids = vec![0i32; 8192];
    let size = i32::try_from(std::mem::size_of_val(pids.as_slice())).ok()?;
    // SAFETY: the buffer is as large as `size` says.
    let count = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), size) };
    pids.truncate(usize::try_from(count).ok()?);
    pids.into_iter().filter(|pid| *pid > 0).find(|pid| {
        let mut path = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        // SAFETY: the buffer has the size that is passed.
        let length =
            unsafe { libc::proc_pidpath(*pid, path.as_mut_ptr().cast(), path.len() as u32) };
        usize::try_from(length)
            .is_ok_and(|length| String::from_utf8_lossy(&path[..length]).ends_with(&ending))
    })
}

/// The app that has the keyboard. It is current only while the main thread runs its run loop.
pub fn frontmost() -> Option<App> {
    let app = NSWorkspace::sharedWorkspace().frontmostApplication()?;
    Some(App::new(&app))
}

/// The open app with this name or bundle id, in any case.
pub fn running(name: &str) -> Option<App> {
    let wanted = name.trim().trim_end_matches(".app").to_lowercase();
    let apps = NSWorkspace::sharedWorkspace().runningApplications();
    let matches = |app: &NSRunningApplication| {
        [app.localizedName(), app.bundleIdentifier()]
            .into_iter()
            .flatten()
            .any(|known| known.to_string().to_lowercase() == wanted)
    };
    let mut found = None;
    for app in apps.iter().filter(|app| matches(app)) {
        // Helpers can share the name of the app they belong to.
        if app.activationPolicy() == NSApplicationActivationPolicy::Regular {
            return Some(App::new(&app));
        }
        found.get_or_insert_with(|| App::new(&app));
    }
    found
}

/// Opens the app and returns once it has started. Without `front`, the user's app stays in front.
pub fn open(name: &str, front: bool) -> Result<App, String> {
    let workspace = NSWorkspace::sharedWorkspace();
    let name = name.trim();
    let url = workspace
        .URLForApplicationWithBundleIdentifier(&NSString::from_str(name))
        .or_else(|| {
            // Deprecated without a replacement that takes a name.
            #[allow(deprecated)]
            let path = workspace.fullPathForApplication(&NSString::from_str(name))?;
            Some(NSURL::fileURLWithPath(&path))
        })
        .ok_or_else(|| format!("No app named {name:?} is installed on this Mac"))?;

    let (send, receive) = mpsc::channel();
    let opened = RcBlock::new(move |app: *mut NSRunningApplication, error: *mut NSError| {
        // SAFETY: AppKit passes valid objects or null.
        let result = match unsafe { (app.as_ref(), error.as_ref()) } {
            (Some(app), _) => Ok(App::new(app)),
            (None, Some(error)) => Err(error.localizedDescription().to_string()),
            (None, None) => Err("macOS gave no reason".into()),
        };
        let _ = send.send(result);
    });
    let configuration = NSWorkspaceOpenConfiguration::configuration();
    configuration.setActivates(front);
    workspace.openApplicationAtURL_configuration_completionHandler(
        &url,
        &configuration,
        Some(&opened),
    );
    receive
        .recv_timeout(LAUNCH_TIMEOUT)
        .map_err(|_| format!("{name} did not start in 20 s"))?
        .map_err(|error| format!("{name} could not be opened: {error}"))
}

pub fn by_pid(pid: i32) -> Option<App> {
    let app = NSRunningApplication::runningApplicationWithProcessIdentifier(pid)?;
    Some(App::new(&app))
}
