//! A write job, and the machinery to run it either in this process or in an
//! elevated helper copy of this executable.
//!
//! The window runs as the normal user. When the user clicks Start, we relaunch
//! this same executable with admin rights (UAC on Windows, pkexec on Linux,
//! the standard admin prompt on macOS) in an internal `--helper` mode. The
//! helper appends JSON progress lines to a temp file that the window tails;
//! creating a second "cancel" file asks the helper to stop. `--helper` is not
//! a user-facing command line.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use russus_core::drive;
use russus_core::image;
use russus_core::partition::Scheme;
use russus_core::unattend::Tweaks;
use russus_core::writer::{self, Event, Options, Stage};

pub const HELPER_FLAG: &str = "--helper";

#[derive(Clone, Debug)]
pub struct Job {
    pub image: PathBuf,
    /// Drive id from [`drive::list`].
    pub device: String,
    pub opts: Options,
    /// Allow non-removable (but never system) drives.
    pub allow_fixed: bool,
}

/// Messages from a running job to whoever displays it.
#[derive(Clone, Debug)]
pub enum Msg {
    Stage(Stage),
    Progress(u64, u64),
    Done(Result<(), String>),
}

/// What the helper process was asked to do.
pub struct HelperRequest {
    pub job: Job,
    pub progress: PathBuf,
    pub cancel: PathBuf,
}

impl Job {
    pub fn needs_elevation(&self) -> bool {
        !drive::is_elevated()
    }

    /// Arguments for the elevated helper (`key=value` pairs after `--helper`).
    fn helper_args(&self, progress: &Path, cancel: &Path) -> Vec<String> {
        let t = &self.opts.tweaks;
        let mut a = vec![
            HELPER_FLAG.to_string(),
            format!("image={}", self.image.to_string_lossy()),
            format!("device={}", self.device),
            format!("scheme={}", self.opts.scheme.to_string().to_lowercase()),
            format!("progress={}", progress.to_string_lossy()),
            format!("cancel={}", cancel.to_string_lossy()),
        ];
        if let Some(l) = &self.opts.label {
            a.push(format!("label={l}"));
        }
        if let Some(u) = &t.local_account {
            a.push(format!("local-user={u}"));
        }
        for (on, name) in [
            (t.bypass_requirements, "bypass-requirements"),
            (t.bypass_online_account, "no-online-account"),
            (t.skip_privacy_questions, "skip-privacy"),
            (self.opts.verify, "verify"),
            (self.allow_fixed, "allow-fixed"),
        ] {
            if on {
                a.push(format!("{name}=1"));
            }
        }
        a
    }
}

/// Parses the arguments following `--helper`.
pub fn parse_helper_args(args: &[String]) -> Result<HelperRequest, String> {
    let mut map = std::collections::HashMap::new();
    for a in args {
        let (k, v) = a.split_once('=').ok_or_else(|| format!("bad helper argument '{a}'"))?;
        map.insert(k.to_string(), v.to_string());
    }
    let get = |k: &str| map.get(k).cloned().ok_or_else(|| format!("missing helper argument '{k}'"));
    let flag = |k: &str| map.get(k).map(|v| v == "1").unwrap_or(false);
    let scheme: Scheme = get("scheme")?.parse()?;
    Ok(HelperRequest {
        job: Job {
            image: get("image")?.into(),
            device: get("device")?,
            opts: Options {
                scheme,
                label: map.get("label").cloned(),
                tweaks: Tweaks {
                    bypass_requirements: flag("bypass-requirements"),
                    bypass_online_account: flag("no-online-account"),
                    local_account: map.get("local-user").cloned(),
                    skip_privacy_questions: flag("skip-privacy"),
                },
                verify: flag("verify"),
            },
            allow_fixed: flag("allow-fixed"),
        },
        progress: get("progress")?.into(),
        cancel: get("cancel")?.into(),
    })
}

/// Runs the job in the current thread. `cb` returns `false` to cancel.
pub fn execute(job: &Job, cb: &mut dyn FnMut(Event) -> bool) -> Result<(), String> {
    let info = image::inspect(&job.image).map_err(|e| format!("can't read image: {e}"))?;
    let mut dev = drive::open(&job.device).map_err(|e| e.to_string())?;
    if !dev.info.removable && !job.allow_fixed {
        return Err(format!("{} is not a removable drive", dev.info.display_name()));
    }
    let r = writer::write_image(&mut dev, &info, &job.opts, cb).map_err(|e| e.to_string());
    let closed = dev.close().map_err(|e| e.to_string());
    r.and(closed)
}

// ---------------------------------------------------------------- protocol

pub fn encode(e: &Event) -> String {
    let v = match e {
        Event::Stage(s) => serde_json::json!({"t": "stage", "stage": s.id()}),
        Event::Progress { done, total } => serde_json::json!({"t": "progress", "done": done, "total": total}),
        Event::Log(m) => serde_json::json!({"t": "log", "msg": m}),
    };
    v.to_string()
}

pub fn encode_done(r: &Result<(), String>) -> String {
    match r {
        Ok(()) => serde_json::json!({"t": "done", "ok": true}).to_string(),
        Err(e) => serde_json::json!({"t": "done", "ok": false, "error": e}).to_string(),
    }
}

pub fn decode(line: &str) -> Option<Msg> {
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    Some(match v["t"].as_str()? {
        "stage" => Msg::Stage(Stage::from_id(v["stage"].as_str()?)?),
        "progress" => Msg::Progress(v["done"].as_u64()?, v["total"].as_u64()?),
        "log" => return None,
        "done" => Msg::Done(if v["ok"].as_bool()? {
            Ok(())
        } else {
            Err(v["error"].as_str().unwrap_or("unknown error").to_string())
        }),
        _ => return None,
    })
}

/// Helper side: run the job, writing protocol lines to `progress` and
/// stopping when `cancel` appears.
pub fn run_helper(req: &HelperRequest) -> Result<(), String> {
    let (job, progress, cancel) = (&req.job, &req.progress, &req.cancel);
    let mut out = OpenOptions::new().create(true).append(true).open(progress).map_err(|e| e.to_string())?;
    let mut cb = |e: Event| {
        let _ = writeln!(out, "{}", encode(&e));
        !cancel.exists()
    };
    let r = execute(job, &mut cb);
    let mut out = OpenOptions::new().create(true).append(true).open(progress).map_err(|e| e.to_string())?;
    let _ = writeln!(out, "{}", encode_done(&r));
    let _ = out.flush();
    r
}

// ---------------------------------------------------------------- runners

/// Runs the job on a background thread of this process.
pub fn spawn_local(job: Job, tx: Sender<Msg>, cancel: Arc<AtomicBool>) -> JoinHandle<()> {
    thread::spawn(move || {
        let tx2 = tx.clone();
        let mut cb = |e: Event| {
            let _ = tx2.send(match e {
                Event::Stage(s) => Msg::Stage(s),
                Event::Progress { done, total } => Msg::Progress(done, total),
                Event::Log(_) => return !cancel.load(Ordering::Relaxed),
            });
            !cancel.load(Ordering::Relaxed)
        };
        let r = execute(&job, &mut cb);
        let _ = tx.send(Msg::Done(r));
    })
}

/// Runs the job in an elevated helper process and relays its progress.
pub fn spawn_elevated(job: Job, tx: Sender<Msg>, cancel: Arc<AtomicBool>) -> Result<JoinHandle<()>, String> {
    let rnd: u64 = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0)
        ^ (std::process::id() as u64) << 32;
    let dir = std::env::temp_dir();
    let progress = dir.join(format!("russus-{rnd:016x}.progress"));
    let cancel_file = dir.join(format!("russus-{rnd:016x}.cancel"));
    File::create(&progress).map_err(|e| format!("can't create {}: {e}", progress.display()))?;
    let _ = fs::remove_file(&cancel_file);

    let args = job.helper_args(&progress, &cancel_file);

    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut child = elevate::launch(&exe, &args)?;

    Ok(thread::spawn(move || {
        let mut pos = 0u64;
        let mut pending = String::new();
        let mut done = false;
        let relay = |pos: &mut u64, pending: &mut String, done: &mut bool| {
            if let Ok(mut f) = File::open(&progress) {
                if f.seek(SeekFrom::Start(*pos)).is_ok() {
                    let mut s = String::new();
                    if let Ok(n) = f.read_to_string(&mut s) {
                        *pos += n as u64;
                        pending.push_str(&s);
                    }
                }
            }
            while let Some(i) = pending.find('\n') {
                let line: String = pending.drain(..=i).collect();
                if let Some(m) = decode(line.trim()) {
                    if matches!(m, Msg::Done(_)) {
                        *done = true;
                    }
                    let _ = tx.send(m);
                }
            }
        };
        loop {
            if cancel.load(Ordering::Relaxed) && !cancel_file.exists() {
                let _ = File::create(&cancel_file);
            }
            relay(&mut pos, &mut pending, &mut done);
            match child.try_wait() {
                Ok(Some(code)) => {
                    relay(&mut pos, &mut pending, &mut done);
                    if !done {
                        let _ = tx.send(Msg::Done(Err(match code {
                            elevate::DECLINED => "administrator permission was not granted".to_string(),
                            c => format!("the helper process stopped unexpectedly (exit code {c})"),
                        })));
                    }
                    break;
                }
                Ok(None) => {}
                Err(e) => {
                    let _ = tx.send(Msg::Done(Err(e)));
                    break;
                }
            }
            thread::sleep(Duration::from_millis(100));
        }
        let _ = fs::remove_file(&progress);
        let _ = fs::remove_file(&cancel_file);
    }))
}

/// Starts a job the right way for this platform and privilege level.
pub fn spawn(job: Job, tx: Sender<Msg>, cancel: Arc<AtomicBool>) -> Result<JoinHandle<()>, String> {
    if job.needs_elevation() {
        spawn_elevated(job, tx, cancel)
    } else {
        Ok(spawn_local(job, tx, cancel))
    }
}

// ---------------------------------------------------------------- elevation

pub mod elevate {
    #[cfg(unix)]
    use std::path::Path;

    /// Exit code we report when the user declined the admin prompt.
    pub const DECLINED: i32 = -1223;

    pub trait Child: Send {
        /// `Some(exit code)` once the process has ended.
        fn try_wait(&mut self) -> Result<Option<i32>, String>;
    }

    #[cfg(unix)]
    struct UnixChild(std::process::Child);

    #[cfg(unix)]
    impl Child for UnixChild {
        fn try_wait(&mut self) -> Result<Option<i32>, String> {
            match self.0.try_wait() {
                Ok(Some(s)) => Ok(Some(match s.code() {
                    // pkexec: 126 = dialog dismissed, 127 = not authorized
                    #[cfg(target_os = "linux")]
                    Some(126) | Some(127) => DECLINED,
                    // osascript exits with 1 when the password prompt is cancelled
                    #[cfg(target_os = "macos")]
                    Some(1) => DECLINED,
                    Some(c) => c,
                    None => -1,
                })),
                Ok(None) => Ok(None),
                Err(e) => Err(e.to_string()),
            }
        }
    }

    #[cfg(target_os = "linux")]
    pub fn launch(exe: &Path, args: &[String]) -> Result<Box<dyn Child>, String> {
        let child = std::process::Command::new("pkexec")
            .arg(exe)
            .args(args)
            .stdin(std::process::Stdio::null())
            .spawn()
            .map_err(|e| match e.kind() {
                std::io::ErrorKind::NotFound => {
                    "pkexec (polkit) was not found; install polkit or run russus with sudo".to_string()
                }
                _ => format!("can't start pkexec: {e}"),
            })?;
        Ok(Box::new(UnixChild(child)))
    }

    #[cfg(target_os = "macos")]
    pub fn launch(exe: &Path, args: &[String]) -> Result<Box<dyn Child>, String> {
        fn sh_quote(s: &str) -> String {
            format!("'{}'", s.replace('\'', "'\\''"))
        }
        let mut cmd = sh_quote(&exe.to_string_lossy());
        for a in args {
            cmd.push(' ');
            cmd.push_str(&sh_quote(a));
        }
        let script = format!(
            "do shell script \"{}\" with prompt \"russus needs administrator rights to write to the drive.\" with administrator privileges",
            cmd.replace('\\', "\\\\").replace('"', "\\\"")
        );
        let child = std::process::Command::new("/usr/bin/osascript")
            .arg("-e")
            .arg(script)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| format!("can't start osascript: {e}"))?;
        Ok(Box::new(UnixChild(child)))
    }

    #[cfg(windows)]
    pub use win::launch;

    #[cfg(windows)]
    mod win {
        use super::{Child, DECLINED};
        use std::ffi::c_void;
        use std::path::Path;

        #[repr(C)]
        struct ShellExecuteInfoW {
            cb_size: u32,
            f_mask: u32,
            hwnd: *mut c_void,
            verb: *const u16,
            file: *const u16,
            parameters: *const u16,
            directory: *const u16,
            n_show: i32,
            h_inst_app: *mut c_void,
            id_list: *mut c_void,
            class: *const u16,
            hkey_class: *mut c_void,
            hot_key: u32,
            h_icon_or_monitor: *mut c_void,
            h_process: *mut c_void,
        }

        #[link(name = "shell32")]
        extern "system" {
            fn ShellExecuteExW(info: *mut ShellExecuteInfoW) -> i32;
        }
        #[link(name = "kernel32")]
        extern "system" {
            fn WaitForSingleObject(h: *mut c_void, ms: u32) -> u32;
            fn GetExitCodeProcess(h: *mut c_void, code: *mut u32) -> i32;
            fn CloseHandle(h: *mut c_void) -> i32;
            fn GetLastError() -> u32;
        }

        const SEE_MASK_NOCLOSEPROCESS: u32 = 0x40;
        const SEE_MASK_NOASYNC: u32 = 0x100;
        const SW_HIDE: i32 = 0;
        const WAIT_OBJECT_0: u32 = 0;
        const ERROR_CANCELLED: u32 = 1223;

        struct WinChild(*mut c_void);
        // The process handle can be used from any thread.
        unsafe impl Send for WinChild {}

        impl Child for WinChild {
            fn try_wait(&mut self) -> Result<Option<i32>, String> {
                unsafe {
                    if WaitForSingleObject(self.0, 0) != WAIT_OBJECT_0 {
                        return Ok(None);
                    }
                    let mut code = 0u32;
                    GetExitCodeProcess(self.0, &mut code);
                    Ok(Some(code as i32))
                }
            }
        }

        impl Drop for WinChild {
            fn drop(&mut self) {
                unsafe { CloseHandle(self.0) };
            }
        }

        fn wide(s: &str) -> Vec<u16> {
            s.encode_utf16().chain(std::iter::once(0)).collect()
        }

        /// Quotes one argument following the CommandLineToArgvW rules.
        pub(crate) fn quote_arg(a: &str) -> String {
            if !a.is_empty() && !a.contains([' ', '\t', '"']) {
                return a.to_string();
            }
            let mut out = String::from('"');
            let mut backslashes = 0;
            for c in a.chars() {
                match c {
                    '\\' => backslashes += 1,
                    '"' => {
                        out.push_str(&"\\".repeat(backslashes * 2 + 1));
                        out.push('"');
                        backslashes = 0;
                    }
                    c => {
                        out.push_str(&"\\".repeat(backslashes));
                        out.push(c);
                        backslashes = 0;
                    }
                }
            }
            out.push_str(&"\\".repeat(backslashes * 2));
            out.push('"');
            out
        }

        pub fn launch(exe: &Path, args: &[String]) -> Result<Box<dyn Child>, String> {
            let params = args.iter().map(|a| quote_arg(a)).collect::<Vec<_>>().join(" ");
            let verb = wide("runas");
            let file = wide(&exe.to_string_lossy());
            let params = wide(&params);
            let mut info = ShellExecuteInfoW {
                cb_size: std::mem::size_of::<ShellExecuteInfoW>() as u32,
                f_mask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
                hwnd: std::ptr::null_mut(),
                verb: verb.as_ptr(),
                file: file.as_ptr(),
                parameters: params.as_ptr(),
                directory: std::ptr::null(),
                n_show: SW_HIDE,
                h_inst_app: std::ptr::null_mut(),
                id_list: std::ptr::null_mut(),
                class: std::ptr::null(),
                hkey_class: std::ptr::null_mut(),
                hot_key: 0,
                h_icon_or_monitor: std::ptr::null_mut(),
                h_process: std::ptr::null_mut(),
            };
            unsafe {
                if ShellExecuteExW(&mut info) == 0 {
                    let err = GetLastError();
                    if err == ERROR_CANCELLED {
                        // Report it like a finished helper that was declined.
                        return Ok(Box::new(Declined));
                    }
                    return Err(format!("can't start the elevated helper (error {err})"));
                }
            }
            if info.h_process.is_null() {
                return Err("the elevated helper did not start".into());
            }
            Ok(Box::new(WinChild(info.h_process)))
        }

        struct Declined;
        impl Child for Declined {
            fn try_wait(&mut self) -> Result<Option<i32>, String> {
                Ok(Some(DECLINED))
            }
        }

        #[cfg(test)]
        mod tests {
            #[test]
            fn quoting() {
                assert_eq!(super::quote_arg("abc"), "abc");
                assert_eq!(super::quote_arg("a b"), "\"a b\"");
                assert_eq!(super::quote_arg(r"C:\x y\"), r#""C:\x y\\""#);
                assert_eq!(super::quote_arg("say \"hi\""), r#""say \"hi\"""#);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocol_roundtrip() {
        let line = encode(&Event::Progress { done: 5, total: 10 });
        assert!(matches!(decode(&line), Some(Msg::Progress(5, 10))));
        let line = encode(&Event::Stage(Stage::Copying));
        assert!(matches!(decode(&line), Some(Msg::Stage(Stage::Copying))));
        let line = encode_done(&Err("boom".into()));
        assert!(matches!(decode(&line), Some(Msg::Done(Err(e))) if e == "boom"));
    }

    #[test]
    fn helper_args_roundtrip() {
        let job = Job {
            image: r"C:\My ISOs\win 11.iso".into(),
            device: "/dev/sdb".into(),
            opts: Options {
                scheme: Scheme::Gpt,
                label: Some("WIN=11".into()),
                tweaks: Tweaks { bypass_requirements: true, local_account: Some("me".into()), ..Default::default() },
                verify: true,
            },
            allow_fixed: false,
        };
        let a = job.helper_args(Path::new("p"), Path::new("c"));
        assert_eq!(a[0], HELPER_FLAG);
        let req = parse_helper_args(&a[1..]).unwrap();
        assert_eq!(req.job.image, job.image);
        assert_eq!(req.job.device, "/dev/sdb");
        assert_eq!(req.job.opts.scheme, Scheme::Gpt);
        assert_eq!(req.job.opts.label.as_deref(), Some("WIN=11"));
        assert_eq!(req.job.opts.tweaks.local_account.as_deref(), Some("me"));
        assert!(req.job.opts.tweaks.bypass_requirements);
        assert!(!req.job.opts.tweaks.bypass_online_account);
        assert!(req.job.opts.verify);
        assert_eq!(req.progress, PathBuf::from("p"));
    }
}
