//! Shared, toolkit-independent GUI logic.
//!
//! Each platform front end (Win32, GTK4, AppKit) only builds native widgets,
//! reads them into a [`Form`], and calls into [`Controller`]. Everything else
//! (validation, the confirmation text, running the job, turning progress into
//! status text) lives here so the three front ends stay small and identical in
//! behaviour.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::sync::Arc;
use std::time::Instant;

use russus_core::drive::{self, DriveInfo};
use russus_core::image::{self, ImageInfo, Kind};
use russus_core::partition::Scheme;
use russus_core::unattend::{validate_user_name, Tweaks};
use russus_core::writer::{Options, Stage};
use russus_core::human_size;

use crate::job::{self, Job, Msg};

#[cfg(target_os = "linux")]
mod gtk;
#[cfg(target_os = "macos")]
mod appkit;
#[cfg(windows)]
mod win32;

pub fn run() {
    #[cfg(windows)]
    win32::run();
    #[cfg(target_os = "linux")]
    gtk::run();
    #[cfg(target_os = "macos")]
    appkit::run();
}

pub const APP_NAME: &str = "russus";
pub const SCHEMES: [(&str, Scheme); 2] = [("MBR", Scheme::Mbr), ("GPT", Scheme::Gpt)];

/// Texts shared by all front ends so they read the same everywhere.
#[allow(dead_code)] // not every front end uses every string
pub mod text {
    pub const DRIVE_PROPERTIES: &str = "Drive Properties";
    pub const DEVICE: &str = "Device";
    pub const BOOT_SELECTION: &str = "Boot selection";
    pub const SELECT: &str = "SELECT";
    pub const PARTITION_SCHEME: &str = "Partition scheme";
    pub const TARGET_SYSTEM: &str = "Target system";
    pub const TARGET_UEFI: &str = "UEFI (non CSM)";
    pub const TARGET_BIOS_UEFI: &str = "BIOS or UEFI";
    pub const VOLUME_LABEL: &str = "Volume label";
    pub const VERIFY: &str = "Verify after writing";
    pub const SHOW_ALL: &str = "List non-removable drives";
    pub const WINDOWS_OPTIONS: &str = "Windows Setup Options";
    pub const BYPASS_REQ: &str = "Remove requirement for 4GB+ RAM, Secure Boot and TPM 2.0";
    pub const BYPASS_ONLINE: &str = "Remove requirement for an online Microsoft account";
    pub const LOCAL_USER: &str = "Create a local account with username:";
    pub const SKIP_PRIVACY: &str = "Skip privacy questions (answer \"No\" to all)";
    pub const STATUS: &str = "Status";
    pub const READY: &str = "Ready";
    pub const START: &str = "START";
    pub const CANCEL: &str = "CANCEL";
    pub const CLOSE: &str = "CLOSE";
    pub const NO_IMAGE: &str = "No image selected — click SELECT or drop an ISO here";
    pub const NO_DRIVES: &str = "No USB drives found";
    pub const CANCEL_QUESTION: &str = "Cancel the operation? The drive will be left unusable until you write it again.";
    pub const FILE_FILTER_NAME: &str = "Disk images (*.iso, *.img)";
}

/// Everything the user entered, read from the widgets.
#[derive(Clone, Debug, Default)]
pub struct Form {
    pub drive: Option<usize>,
    pub scheme: usize,
    pub label: String,
    pub verify: bool,
    pub show_all: bool,
    pub bypass_requirements: bool,
    pub bypass_online_account: bool,
    pub local_user_enabled: bool,
    pub local_user: String,
    pub skip_privacy: bool,
}

/// What a front end should show after [`Controller::poll`].
#[derive(Clone, Debug, Default)]
pub struct Status {
    pub text: String,
    /// 0.0 ..= 1.0, or `None` for "busy, unknown amount".
    pub fraction: Option<f64>,
}

pub enum Finished {
    Success(String),
    Failed(String),
    Cancelled,
}

struct Running {
    rx: Receiver<Msg>,
    cancel: Arc<AtomicBool>,
    stage: Stage,
    done: u64,
    total: u64,
    stage_start: Instant,
    started: Instant,
    drive_name: String,
}

pub struct Controller {
    pub drives: Vec<DriveInfo>,
    pub image: Option<ImageInfo>,
    running: Option<Running>,
}

impl Controller {
    pub fn new() -> Self {
        Controller { drives: Vec::new(), image: None, running: None }
    }

    /// Re-reads the drive list. Returns the index the previously selected
    /// drive now has (so the selection survives a refresh).
    pub fn refresh_drives(&mut self, show_all: bool, selected: Option<usize>) -> Option<usize> {
        let prev = selected.and_then(|i| self.drives.get(i)).map(|d| d.id.clone());
        self.drives = drive::list(show_all).unwrap_or_default();
        if !show_all {
            self.drives.retain(|d| !d.system);
        }
        self.drives.retain(|d| !d.system); // system drives are never offered
        match prev {
            Some(id) => self.drives.iter().position(|d| d.id == id).or(if self.drives.is_empty() { None } else { Some(0) }),
            None if !self.drives.is_empty() => Some(0),
            None => None,
        }
    }

    pub fn drive_names(&self) -> Vec<String> {
        self.drives.iter().map(|d| d.display_name()).collect()
    }

    pub fn load_image(&mut self, path: &Path) -> Result<(), String> {
        match image::inspect(path) {
            Ok(i) => {
                self.image = Some(i);
                Ok(())
            }
            Err(e) => {
                self.image = None;
                Err(format!("Can't use {}:\n{e}", path.display()))
            }
        }
    }

    pub fn image_path(&self) -> Option<PathBuf> {
        self.image.as_ref().map(|i| i.path.clone())
    }

    pub fn image_summary(&self) -> String {
        match &self.image {
            Some(i) => i.summary(),
            None => text::NO_IMAGE.to_string(),
        }
    }

    pub fn default_label(&self) -> String {
        self.image.as_ref().map(|i| image::fat_label(&i.label)).unwrap_or_default()
    }

    /// Windows options and partition scheme only apply to Windows images.
    pub fn is_windows_image(&self) -> bool {
        matches!(self.image.as_ref().map(|i| &i.kind), Some(Kind::Windows(_)))
    }

    pub fn is_running(&self) -> bool {
        self.running.is_some()
    }

    /// Validates the form. On success returns the job and the confirmation
    /// question to show before wiping the drive.
    pub fn prepare(&self, f: &Form) -> Result<(Job, String), String> {
        let image = self.image.as_ref().ok_or("Select an image first.")?;
        let drive = f.drive.and_then(|i| self.drives.get(i)).ok_or("Select a target drive first.")?;
        let local_account = if f.local_user_enabled {
            validate_user_name(&f.local_user)?;
            Some(f.local_user.trim().to_string())
        } else {
            None
        };
        let label = f.label.trim();
        let job = Job {
            image: image.path.clone(),
            device: drive.id.clone(),
            opts: Options {
                scheme: SCHEMES.get(f.scheme).map(|s| s.1).unwrap_or(Scheme::Mbr),
                label: if label.is_empty() { None } else { Some(label.to_string()) },
                tweaks: Tweaks {
                    bypass_requirements: f.bypass_requirements,
                    bypass_online_account: f.bypass_online_account,
                    local_account,
                    skip_privacy_questions: f.skip_privacy,
                },
                verify: f.verify,
            },
            allow_fixed: !drive.removable,
        };
        let mut q = format!(
            "WARNING: ALL DATA ON THIS DRIVE WILL BE DESTROYED.\n\n{}\n\nTo continue with this operation, click OK. To quit, click Cancel.",
            drive.display_name()
        );
        if !drive.removable {
            q = format!("This is NOT a removable drive.\n\n{q}");
        }
        if let Kind::Windows(w) = &image.kind {
            if w.needs_exfat() {
                q += "\n\nNote: this image has a file larger than 4 GB that can't be split, so the drive will use exFAT. \
                      To boot from it, Secure Boot must be turned off on the target PC.";
            }
        }
        Ok((job, q))
    }

    /// What the drive will boot on. MBR drives also get a legacy BIOS boot
    /// loader, except for images that need exFAT (Windows can't boot from
    /// exFAT on BIOS).
    pub fn target_system(&self, scheme: usize) -> &'static str {
        let exfat = matches!(&self.image, Some(ImageInfo { kind: Kind::Windows(w), .. }) if w.needs_exfat());
        match SCHEMES.get(scheme).map(|s| s.1) {
            Some(Scheme::Mbr) if !exfat => text::TARGET_BIOS_UEFI,
            _ => text::TARGET_UEFI,
        }
    }

    pub fn start(&mut self, job: Job) -> Result<(), String> {
        let (tx, rx) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let drive_name = self.drives.iter().find(|d| d.id == job.device).map(|d| d.display_name()).unwrap_or_default();
        job::spawn(job, tx, cancel.clone())?;
        self.running = Some(Running {
            rx,
            cancel,
            stage: Stage::Preparing,
            done: 0,
            total: 0,
            stage_start: Instant::now(),
            started: Instant::now(),
            drive_name,
        });
        Ok(())
    }

    pub fn cancel(&mut self) {
        if let Some(r) = &self.running {
            r.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Drains progress messages. Call it every ~100 ms while running.
    pub fn poll(&mut self) -> (Status, Option<Finished>) {
        let Some(r) = self.running.as_mut() else {
            return (Status { text: text::READY.into(), fraction: Some(0.0) }, None);
        };
        let mut finished = None;
        loop {
            match r.rx.try_recv() {
                Ok(Msg::Stage(s)) => {
                    r.stage = s;
                    r.done = 0;
                    r.total = 0;
                    r.stage_start = Instant::now();
                }
                Ok(Msg::Progress(d, t)) => {
                    r.done = d;
                    r.total = t;
                }
                Ok(Msg::Done(res)) => {
                    let cancelled = r.cancel.load(Ordering::Relaxed);
                    finished = Some(match res {
                        Ok(()) => {
                            let secs = r.started.elapsed().as_secs();
                            Finished::Success(format!(
                                "Done in {}:{:02}. {} is ready to boot.",
                                secs / 60,
                                secs % 60,
                                r.drive_name
                            ))
                        }
                        Err(_) if cancelled => Finished::Cancelled,
                        Err(e) => Finished::Failed(e),
                    });
                    break;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    finished = Some(Finished::Failed("the write job stopped unexpectedly".into()));
                    break;
                }
            }
        }
        let status = if r.cancel.load(Ordering::Relaxed) && finished.is_none() {
            Status { text: "Cancelling…".into(), fraction: None }
        } else if r.total > 0 {
            let frac = r.done as f64 / r.total as f64;
            let secs = r.stage_start.elapsed().as_secs_f64();
            let mut t = format!(
                "{}: {:.1}% ({} of {})",
                r.stage.label(),
                frac * 100.0,
                human_size(r.done),
                human_size(r.total)
            );
            if secs > 2.0 && r.done > 0 {
                let speed = r.done as f64 / secs;
                let left = ((r.total - r.done) as f64 / speed) as u64;
                t += &format!(" – {}/s, {}:{:02} left", human_size(speed as u64), left / 60, left % 60);
            }
            Status { text: t, fraction: Some(frac) }
        } else {
            Status { text: format!("{}…", r.stage.label()), fraction: None }
        };
        if finished.is_some() {
            self.running = None;
        }
        (status, finished)
    }
}
