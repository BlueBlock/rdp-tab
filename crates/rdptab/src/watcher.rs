//! Background strictly read-only `.rdp` folder watcher.
//!
//! Periodically compares lightweight directory snapshots (`snapshot_rdp_directory`)
//! and only re-parses `.rdp` files when changes are detected or when the user
//! requests a manual refresh. Never creates, modifies, or deletes any `.rdp` file,
//! preserving `rdpsign.exe` signatures and clean separation from `RdpCraft`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use rdptab_core::{
    ImportedRdp, RdpDirSnapshot, scan_rdp_directory_recursive, snapshot_rdp_directory,
};
use tokio::sync::{mpsc, watch};

const WATCH_POLL_INTERVAL: Duration = Duration::from_secs(2);
const WATCH_MAX_DEPTH: usize = 4;

/// Discovered read-only `.rdp` entries for one configured watch root.
#[derive(Debug, Clone)]
pub struct WatchedFolderState {
    /// Configured root folder path.
    pub root: PathBuf,
    /// Successfully parsed `.rdp` files inside `root` (and subfolders up to depth 4).
    pub imported: Vec<ImportedRdp>,
    /// Per-file parse errors encountered during scan.
    pub file_errors: Vec<(PathBuf, String)>,
    /// Root-level error if the directory does not exist or cannot be read.
    pub root_error: Option<String>,
}

/// Complete snapshot of all watched `.rdp` directories sent from the background watcher to the UI.
#[derive(Debug, Clone, Default)]
pub struct RdpWatchSnapshot {
    /// Per-root scan results in user-configured watch order.
    pub folders: Vec<WatchedFolderState>,
}

impl RdpWatchSnapshot {
    /// Returns the total count of discovered `.rdp` files across all watched folders.
    pub fn total_rdp_files(&self) -> usize {
        self.folders.iter().map(|f| f.imported.len()).sum()
    }

    /// Iterates over every `(watch_root, imported_rdp)` pair across all watched folders.
    pub fn all_imported(&self) -> impl Iterator<Item = (&Path, &ImportedRdp)> {
        self.folders.iter().flat_map(|folder| {
            folder
                .imported
                .iter()
                .map(move |rdp| (folder.root.as_path(), rdp))
        })
    }
}

#[derive(Debug)]
enum WatcherCommand {
    SetDirs(Vec<PathBuf>),
    ForceRefresh,
    Shutdown,
}

/// Handle for the background read-only `.rdp` folder watcher task.
pub struct RdpFolderWatcher {
    cmd_tx: mpsc::Sender<WatcherCommand>,
    update_rx: watch::Receiver<RdpWatchSnapshot>,
}

impl RdpFolderWatcher {
    /// Spawns the background read-only watcher on `rt`.
    pub fn spawn(
        rt: &tokio::runtime::Handle,
        initial_dirs: Vec<PathBuf>,
        wake_ui: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel(16);
        let (update_tx, update_rx) = watch::channel(RdpWatchSnapshot::default());
        rt.spawn(run_watcher_loop(initial_dirs, cmd_rx, update_tx, wake_ui));
        Self { cmd_tx, update_rx }
    }

    /// Replaces the list of watched `.rdp` directories and triggers an immediate scan.
    pub fn set_dirs(&self, dirs: Vec<PathBuf>) {
        let _ = self.cmd_tx.try_send(WatcherCommand::SetDirs(dirs));
    }

    /// Forces an immediate read-only rescan of all watched `.rdp` directories.
    pub fn request_refresh(&self) {
        let _ = self.cmd_tx.try_send(WatcherCommand::ForceRefresh);
    }

    /// Returns the newest snapshot if the background watcher published an update since last poll.
    pub fn poll_latest(&mut self) -> Option<RdpWatchSnapshot> {
        if self.update_rx.has_changed().unwrap_or(false) {
            Some(self.update_rx.borrow_and_update().clone())
        } else {
            None
        }
    }

    /// Requests immediate background watcher termination.
    pub fn shutdown(&self) {
        let _ = self.cmd_tx.try_send(WatcherCommand::Shutdown);
    }
}

async fn run_watcher_loop(
    mut dirs: Vec<PathBuf>,
    mut cmd_rx: mpsc::Receiver<WatcherCommand>,
    update_tx: watch::Sender<RdpWatchSnapshot>,
    wake_ui: Arc<dyn Fn() + Send + Sync>,
) {
    let mut cached_snaps: HashMap<PathBuf, Option<RdpDirSnapshot>> = HashMap::new();
    let mut cached_states: HashMap<PathBuf, WatchedFolderState> = HashMap::new();

    if !dirs.is_empty()
        && let Some(snapshot) =
            scan_changed_dirs(&dirs, &mut cached_snaps, &mut cached_states, true).await
    {
        emit_snapshot(&update_tx, &wake_ui, snapshot);
    }

    let mut ticker = tokio::time::interval(WATCH_POLL_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // Consume immediate first tick since we already performed the initial scan above.
    ticker.tick().await;

    loop {
        tokio::select! {
            biased;

            maybe_cmd = cmd_rx.recv() => {
                match maybe_cmd {
                    Some(WatcherCommand::SetDirs(new_dirs)) => {
                        dirs = new_dirs;
                        cached_snaps.retain(|k, _| dirs.contains(k));
                        cached_states.retain(|k, _| dirs.contains(k));
                        if let Some(snapshot) =
                            scan_changed_dirs(&dirs, &mut cached_snaps, &mut cached_states, true).await
                        {
                            emit_snapshot(&update_tx, &wake_ui, snapshot);
                        } else if dirs.is_empty() {
                            emit_snapshot(&update_tx, &wake_ui, RdpWatchSnapshot::default());
                        }
                    }
                    Some(WatcherCommand::ForceRefresh) => {
                        if let Some(snapshot) =
                            scan_changed_dirs(&dirs, &mut cached_snaps, &mut cached_states, true).await
                        {
                            emit_snapshot(&update_tx, &wake_ui, snapshot);
                        }
                    }
                    Some(WatcherCommand::Shutdown) | None => break,
                }
            }

            _ = ticker.tick() => {
                if dirs.is_empty() {
                    continue;
                }
                if let Some(snapshot) =
                    scan_changed_dirs(&dirs, &mut cached_snaps, &mut cached_states, false).await
                {
                    emit_snapshot(&update_tx, &wake_ui, snapshot);
                }
            }
        }
    }
}

fn emit_snapshot(
    update_tx: &watch::Sender<RdpWatchSnapshot>,
    wake_ui: &Arc<dyn Fn() + Send + Sync>,
    snapshot: RdpWatchSnapshot,
) {
    let _ = update_tx.send_replace(snapshot);
    wake_ui();
}

async fn scan_changed_dirs(
    dirs: &[PathBuf],
    cached_snaps: &mut HashMap<PathBuf, Option<RdpDirSnapshot>>,
    cached_states: &mut HashMap<PathBuf, WatchedFolderState>,
    force: bool,
) -> Option<RdpWatchSnapshot> {
    let dirs_owned = dirs.to_vec();
    let prev_snaps = cached_snaps.clone();
    let prev_states = cached_states.clone();

    let scan_result = tokio::task::spawn_blocking(move || {
        let mut changed = force;
        let mut next_snaps = HashMap::with_capacity(dirs_owned.len());
        let mut next_states = HashMap::with_capacity(dirs_owned.len());
        let mut ordered = Vec::with_capacity(dirs_owned.len());

        for dir in dirs_owned {
            let snap_opt = snapshot_rdp_directory(&dir, WATCH_MAX_DEPTH).ok();
            let dir_changed =
                force || prev_snaps.get(&dir) != Some(&snap_opt) || !prev_states.contains_key(&dir);

            let state = if dir_changed {
                changed = true;
                match scan_rdp_directory_recursive(&dir, WATCH_MAX_DEPTH) {
                    Ok(report) => WatchedFolderState {
                        root: dir.clone(),
                        imported: report.imported,
                        file_errors: report.errors,
                        root_error: None,
                    },
                    Err(err) => WatchedFolderState {
                        root: dir.clone(),
                        imported: Vec::new(),
                        file_errors: Vec::new(),
                        root_error: Some(err.to_string()),
                    },
                }
            } else {
                prev_states
                    .get(&dir)
                    .cloned()
                    .unwrap_or_else(|| WatchedFolderState {
                        root: dir.clone(),
                        imported: Vec::new(),
                        file_errors: Vec::new(),
                        root_error: None,
                    })
            };

            next_snaps.insert(dir.clone(), snap_opt);
            next_states.insert(dir, state.clone());
            ordered.push(state);
        }

        (
            changed,
            next_snaps,
            next_states,
            RdpWatchSnapshot { folders: ordered },
        )
    })
    .await
    .ok()?;

    let (changed, next_snaps, next_states, snapshot) = scan_result;
    *cached_snaps = next_snaps;
    *cached_states = next_states;
    changed.then_some(snapshot)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[test]
    fn watcher_detects_initial_and_added_rdp_files_without_mutation() {
        let dir = std::env::temp_dir().join(format!("rdptab_watcher_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let original_bytes = b"full address:s:srv-a.example.invalid:3389\nsignature:s:SIG_A\n";
        let file_a = dir.join("SrvA.rdp");
        std::fs::write(&file_a, original_bytes).unwrap();

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let wakes = Arc::new(AtomicUsize::new(0));
        let wakes_cb = Arc::clone(&wakes);
        let mut watcher = RdpFolderWatcher::spawn(
            rt.handle(),
            vec![dir.clone()],
            Arc::new(move || {
                wakes_cb.fetch_add(1, Ordering::Relaxed);
            }),
        );

        let initial = rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(3), watcher.update_rx.changed())
                .await
                .unwrap()
                .unwrap();
            watcher.update_rx.borrow_and_update().clone()
        });
        assert_eq!(initial.total_rdp_files(), 1);
        assert!(initial.folders[0].imported[0].is_signed);

        // Add a second file and trigger manual refresh.
        std::fs::write(
            dir.join("SrvB.rdp"),
            b"full address:s:srv-b.example.invalid:3390\n",
        )
        .unwrap();
        watcher.request_refresh();

        let refreshed = rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(3), watcher.update_rx.changed())
                .await
                .unwrap()
                .unwrap();
            watcher.update_rx.borrow_and_update().clone()
        });
        assert_eq!(refreshed.total_rdp_files(), 2);
        assert!(wakes.load(Ordering::Relaxed) >= 2);

        // Signed `.rdp` file remains byte-for-byte untouched.
        assert_eq!(std::fs::read(&file_a).unwrap(), original_bytes);

        watcher.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
