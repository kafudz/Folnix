//! File operations from a tab: compress/extract, drops to disk, background operations.

use super::*;
use crate::ops::Resolution;
use crate::ui::queue;

impl BrowserPage {
    /// Compress the current selection into a new archive in the current folder.
    pub(crate) fn compress_selection(&self, format: ArchiveFormat) {
        let sources = self.selected_paths();
        if sources.is_empty() {
            return;
        }
        let directory = self.path.borrow().clone();
        let destination = match archive::default_archive_path(&directory, &sources, format) {
            Ok(path) => path,
            Err(error) => {
                crate::dialogs::show_error(
                    Some(&self.window),
                    &format!("Cannot compress: {error}"),
                );
                return;
            }
        };
        let name = destination
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let total_bytes: u64 = sources
            .iter()
            .map(|source| crate::format::transfer_source_bytes(source))
            .sum();
        self.spawn_operation_with_progress("Compressing", move |progress, _cancel, _ask| {
            archive::compress_with_progress(
                &sources,
                &destination,
                format,
                &mut |done, _total, entry| progress(done, Some(total_bytes), entry),
            )
            .map(|_| format!("Created {name}"))
            .map_err(|error| format!("Compression failed: {error}"))
        });
    }

    /// Extract the selected archive, either next to it or into a chosen folder.
    pub(crate) fn extract_selection(&self, choose_folder: bool) {
        let paths = self.selected_paths();
        let [archive_path] = paths.as_slice() else {
            return;
        };
        let archive_path = archive_path.clone();
        let mut destination = self.path.borrow().clone();
        if choose_folder {
            let dialog = gtk::FileChooserNative::new(
                Some("Extract to…"),
                Some(&self.window),
                gtk::FileChooserAction::SelectFolder,
                Some("Extract"),
                Some("Cancel"),
            );
            let _ = dialog.set_current_folder(&destination);
            if dialog.run() != gtk::ResponseType::Accept {
                return;
            }
            match dialog.filename() {
                Some(chosen) => destination = chosen,
                None => return,
            }
        }
        // Ask before starting the worker. An unreadable archive falls
        // through, and extraction reports why.
        let password = if archive::needs_password(&archive_path).unwrap_or(false) {
            match crate::dialogs::ask_password(&self.window, &archive_path) {
                Some(password) => Some(password),
                None => return,
            }
        } else {
            None
        };
        self.spawn_operation_with_progress("Extracting", move |progress, cancel, _ask| {
            archive::extract_with_password(
                &archive_path,
                &destination,
                &archive::ExtractLimits::from_env(),
                cancel,
                password.as_deref(),
                &mut |done, total, entry| progress(done, total, entry),
            )
            .map(|path| format!("Extracted to {}", path.display()))
            .map_err(|error| format!("Extraction failed: {error}"))
        });
    }

    /// Drag-and-drop drop: a cross-device drop copies instead of moving,
    /// matching other file managers.
    pub(crate) fn drop_paths(&self, destination: PathBuf, paths: Vec<PathBuf>, copy: bool) {
        self.transfer_paths_inner(destination, paths, copy, false);
    }

    /// Explicit copy/move (the other-pane context actions): a cross-device
    /// move really moves (copy-then-delete), it does not silently copy.
    /// Returns `false` if the user cancelled or nothing could be started.
    pub(crate) fn transfer_paths_to(
        &self,
        destination: PathBuf,
        paths: Vec<PathBuf>,
        copy: bool,
    ) -> bool {
        self.transfer_paths_inner(destination, paths, copy, true)
    }

    /// Copy each item next to itself under a free name.
    pub(crate) fn duplicate_paths(&self, paths: Vec<PathBuf>) {
        let mut taken = std::collections::HashSet::new();
        let transfers: Vec<_> = paths
            .into_iter()
            .filter_map(|source| {
                let target = crate::transfer::keep_both_name(&source, &taken)?;
                taken.insert(target.clone());
                Some(crate::transfer::DropTransfer {
                    source,
                    target,
                    exists: false,
                    replace: false,
                })
            })
            .collect();
        if !transfers.is_empty() {
            self.run_transfers(transfers, true);
        }
    }

    /// Queue planned transfers and report on the progress card.
    fn run_transfers(&self, transfers: Vec<crate::transfer::DropTransfer>, copy: bool) {
        let total_bytes: u64 = transfers
            .iter()
            .map(|transfer| crate::format::transfer_source_bytes(&transfer.source))
            .sum();
        self.spawn_operation_with_progress(
            if copy { "Copying" } else { "Moving" },
            move |progress, cancel, ask| {
                let mut done = 0u64;
                let mut count = 0usize;
                let mut skipped = 0usize;
                let mut skip_all = false;
                // One answer for a failed item, at any depth.
                let mut resolve = |path: &std::path::Path, error: &std::io::Error| {
                    use crate::transfer::Answer;
                    if skip_all {
                        return Resolution::Skip;
                    }
                    match ask(format!("{}\n\n{error}", path.display())) {
                        Answer::Retry => Resolution::Retry,
                        Answer::Skip => Resolution::Skip,
                        Answer::SkipAll => {
                            skip_all = true;
                            Resolution::Skip
                        }
                        Answer::Cancel => Resolution::Cancel,
                    }
                };
                for transfer in transfers {
                    let policy = if transfer.replace {
                        ExistingTarget::Replace
                    } else {
                        ExistingTarget::Refuse
                    };
                    let display = transfer
                        .source
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_else(|| transfer.target.to_string_lossy().into_owned());
                    loop {
                        progress(done, Some(total_bytes), &display);
                        let result = ops::transfer_path(
                            &transfer.source,
                            &transfer.target,
                            policy,
                            copy,
                            &mut |bytes| {
                                done += bytes;
                                progress(done, Some(total_bytes), &display);
                            },
                            Some(cancel),
                            &mut resolve,
                        );
                        match result {
                            Ok(missed) => {
                                count += 1;
                                skipped += missed;
                                break;
                            }
                            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {
                                return Err("Cancelled".to_owned());
                            }
                            Err(error) => match resolve(&transfer.source, &error) {
                                Resolution::Retry => {}
                                Resolution::Skip => {
                                    skipped += 1;
                                    break;
                                }
                                Resolution::Cancel => return Err("Cancelled".to_owned()),
                            },
                        }
                    }
                }
                let verb = if copy { "copied" } else { "moved" };
                Ok(match skipped {
                    0 => format!("{count} item(s) {verb}"),
                    _ if copy => format!("{count} item(s) copied, {skipped} skipped"),
                    _ => format!(
                        "{count} item(s) moved, {skipped} skipped; originals with skips were kept"
                    ),
                })
            },
        );
    }

    fn transfer_paths_inner(
        &self,
        destination: PathBuf,
        paths: Vec<PathBuf>,
        copy: bool,
        explicit: bool,
    ) -> bool {
        if paths.is_empty() {
            return false;
        }
        if !destination.is_dir() {
            crate::dialogs::show_error(
                Some(&self.window),
                &format!("{} is not a folder", destination.display()),
            );
            return false;
        }

        let trash = TrashContext::default();
        if trash.is_files_dir(&destination) {
            self.spawn_operation("Moving to Trash…", move || {
                let mut count = 0usize;
                for path in paths {
                    trash.trash(&path).map_err(|error| error.to_string())?;
                    count += 1;
                }
                Ok(format!("{count} item(s) moved to Trash"))
            });
            return true;
        }

        // Between different devices (local disk vs USB drive, PC vs phone)
        // a drag copies instead of moving: the source stays put, matching
        // other file managers. Same-device drops keep move semantics. An
        // explicit Move action keeps move semantics across devices.
        let copy = copy
            || (!explicit
                && paths
                    .iter()
                    .any(|source| crate::transfer::cross_device(source, &destination)));

        // Plan on the UI thread so the conflict prompt can run before any
        // worker starts touching the filesystem. The worker only receives the
        // resulting transfer list.
        let mut transfers = match crate::transfer::plan_drop(&destination, paths, copy) {
            Ok(transfers) => transfers,
            Err(error) => {
                crate::dialogs::show_error(Some(&self.window), &error);
                return false;
            }
        };
        if transfers.is_empty() {
            return false;
        }

        let conflicts: Vec<PathBuf> = transfers
            .iter()
            .filter(|transfer| transfer.exists)
            .map(|transfer| transfer.target.clone())
            .collect();
        if !conflicts.is_empty() {
            match crate::dialogs::ask_replace_conflicts(&self.window, &conflicts) {
                crate::dialogs::ConflictChoice::Cancel => return false,
                crate::dialogs::ConflictChoice::Skip => {
                    transfers.retain(|transfer| !transfer.exists)
                }
                crate::dialogs::ConflictChoice::KeepBoth => {
                    let mut taken: std::collections::HashSet<PathBuf> =
                        transfers.iter().map(|t| t.target.clone()).collect();
                    for transfer in transfers.iter_mut().filter(|t| t.exists) {
                        if let Some(free) =
                            crate::transfer::keep_both_name(&transfer.target, &taken)
                        {
                            taken.insert(free.clone());
                            transfer.target = free;
                        }
                    }
                }
                crate::dialogs::ConflictChoice::Replace => {
                    for transfer in &mut transfers {
                        transfer.replace = transfer.exists;
                    }
                }
            }
        }
        if transfers.is_empty() {
            return false;
        }

        self.run_transfers(transfers, copy);
        true
    }

    pub(crate) fn spawn_operation<F>(&self, label: &str, operation: F)
    where
        F: FnOnce() -> Result<String, String> + Send + 'static,
    {
        self.set_status(label);
        let page = self.clone();
        let label = label.to_owned();
        // Keeps Folnix running if the window closes before this is done.
        let hold = self.state.app.hold();
        let (sender, receiver) = async_channel::unbounded();
        let status = label.clone();
        spawn_forwarder(receiver, move |event: Option<Result<String, String>>| {
            let _keep = &hold;
            let Some(result) = event else {
                page.set_status(&status);
                return true;
            };
            match result {
                Ok(message) => {
                    page.set_status(&message);
                    page.reload();
                    // Trash contents may have changed, so refresh the sidebar
                    // icon between its empty and full variants.
                    if let Some(main) = page.main_window() {
                        main.rebuild_sidebar();
                    }
                }
                Err(error) => {
                    page.set_status("Operation failed");
                    crate::dialogs::show_error(Some(&page.window), &error);
                }
            }
            false
        });
        let token = crate::scheduler::CancellationToken::new();
        let cancelled = token.clone();
        let waiting = queue::submit(token, move || {
            // Quitting cancels what has not started yet.
            let result = if cancelled.is_cancelled() {
                Err("Cancelled".to_owned())
            } else {
                let _ = sender.send_blocking(None);
                operation()
            };
            let _ = sender.send_blocking(Some(result));
        });
        if waiting {
            self.set_status(&format!("Queued: {label}"));
        }
    }

    /// Like [`Self::spawn_operation`], but the worker reports byte progress
    /// (cumulative done bytes + current item name) so the status bar can
    /// show a live transfer percentage. Reports are throttled to at most
    /// one per MiB (plus one per item change).
    /// The Cancel button: stop this page's running transfer, else drop
    /// its next waiting one.
    pub(crate) fn cancel_transfer(&self) {
        if let Some(token) = self.transfer_cancel.borrow().clone() {
            token.cancel();
            self.set_status("Cancelling…");
            return;
        }
        let waiting = self
            .transfer_waiting
            .borrow()
            .iter()
            .find(|(token, _)| !token.is_cancelled())
            .map(|(token, _)| token.clone());
        if let Some(token) = waiting {
            token.cancel();
            self.set_status("Cancelled");
            self.show_waiting();
        }
    }

    /// Show the card for the next waiting transfer, or hide it.
    fn show_waiting(&self) {
        if self.transfer_cancel.borrow().is_some() {
            return;
        }
        let next = self
            .transfer_waiting
            .borrow()
            .iter()
            .find(|(token, _)| !token.is_cancelled())
            .map(|(_, label)| label.clone());
        match next {
            Some(label) => self.show_transfer(&label, "Waiting for another operation…", Some(0.0)),
            None => self.hide_transfer(),
        }
    }

    pub(crate) fn spawn_operation_with_progress<F>(&self, label: &str, operation: F)
    where
        F: FnOnce(
                &(dyn Fn(u64, Option<u64>, &str) + Send + Sync),
                &crate::scheduler::CancellationToken,
                &dyn Fn(String) -> crate::transfer::Answer,
            ) -> Result<String, String>
            + Send
            + 'static,
    {
        let token = crate::scheduler::CancellationToken::new();
        let hold = self.state.app.hold();
        let page = self.clone();
        let label = label.to_owned();
        let waiting_label = label.clone();
        let (sender, receiver) = async_channel::unbounded();
        let job = token.clone();
        spawn_forwarder(
            receiver,
            move |event: crate::transfer::TransferEvent| match event {
                crate::transfer::TransferEvent::Started => {
                    let _keep = &hold;
                    page.transfer_waiting
                        .borrow_mut()
                        .retain(|(waiting, _)| !waiting.same_as(&job));
                    *page.transfer_cancel.borrow_mut() = Some(job.clone());
                    page.show_transfer(&label, "", Some(0.0));
                    true
                }
                crate::transfer::TransferEvent::Progress(done, total, name) => {
                    let (detail, fraction) = match total {
                        Some(total) if total > 0 => {
                            let fraction = done as f64 / total as f64;
                            (
                                format!("{name} — {:.0}%", (fraction * 100.0).clamp(0.0, 100.0)),
                                Some(fraction),
                            )
                        }
                        _ if done > 0 => (
                            format!("{name} ({})", crate::format::format_size(done)),
                            None,
                        ),
                        _ => (format!("{name}…"), None),
                    };
                    page.show_transfer(&label, &detail, fraction);
                    true
                }
                crate::transfer::TransferEvent::Problem(message, reply) => {
                    // Outside the event forwarder: the dialog runs its
                    // own main loop.
                    let window = page.window.clone();
                    glib::idle_add_local_once(move || {
                        // With the window closed there is nobody to ask.
                        let answer = if window.is_visible() {
                            crate::dialogs::ask_failed_item(&window, &message)
                        } else {
                            crate::transfer::Answer::Cancel
                        };
                        let _ = reply.send(answer);
                    });
                    true
                }
                crate::transfer::TransferEvent::Done(result) => {
                    // A transfer cancelled while waiting never started.
                    page.transfer_waiting
                        .borrow_mut()
                        .retain(|(waiting, _)| !waiting.same_as(&job));
                    if page
                        .transfer_cancel
                        .borrow()
                        .as_ref()
                        .is_some_and(|running| running.same_as(&job))
                    {
                        page.transfer_cancel.borrow_mut().take();
                    }
                    page.show_waiting();
                    let result = match result {
                        // The user asked for it: no error dialog.
                        Err(_) if job.is_cancelled() => Ok("Cancelled".to_owned()),
                        other => other,
                    };
                    match result {
                        Ok(message) => {
                            page.set_status(&message);
                            page.reload();
                            if let Some(main) = page.main_window() {
                                main.rebuild_sidebar();
                            }
                        }
                        Err(error) => {
                            page.set_status("Operation failed");
                            crate::dialogs::show_error(Some(&page.window), &error);
                        }
                    }
                    false
                }
            },
        );
        self.transfer_waiting
            .borrow_mut()
            .push((token.clone(), waiting_label.clone()));
        let waiting = queue::submit(token.clone(), move || {
            if token.is_cancelled() {
                let _ = sender.send_blocking(crate::transfer::TransferEvent::Done(Err(
                    "Cancelled".to_owned(),
                )));
                return;
            }
            let _ = sender.send_blocking(crate::transfer::TransferEvent::Started);
            let last = std::sync::Arc::new(std::sync::Mutex::new((0u64, String::new())));
            let progress = {
                let sender = sender.clone();
                let last = std::sync::Arc::clone(&last);
                move |done: u64, total: Option<u64>, name: &str| {
                    let mut last = last.lock().unwrap_or_else(|e| e.into_inner());
                    let advanced = done >= last.0.saturating_add(1024 * 1024)
                        || total.is_some_and(|total| done >= total);
                    if name != last.1 || advanced {
                        *last = (done, name.to_owned());
                        let _ = sender.send_blocking(crate::transfer::TransferEvent::Progress(
                            done,
                            total,
                            name.to_owned(),
                        ));
                    }
                }
            };
            let ask = {
                let sender = sender.clone();
                move |message: String| {
                    let (reply, answer) = std::sync::mpsc::sync_channel(1);
                    let _ = sender
                        .send_blocking(crate::transfer::TransferEvent::Problem(message, reply));
                    // A closed window drops the sender: stop safely.
                    answer.recv().unwrap_or(crate::transfer::Answer::Cancel)
                }
            };
            let result = operation(&progress, &token, &ask);
            let _ = sender.send_blocking(crate::transfer::TransferEvent::Done(result));
        });
        if waiting {
            self.set_status(&format!("Queued: {waiting_label}"));
        }
        self.show_waiting();
    }
}
