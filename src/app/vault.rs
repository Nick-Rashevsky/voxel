use super::*;

impl Viewer {
    pub(super) fn vault_modal(&mut self, ctx: &Context) {
        use crate::vault::ui::Action;
        if !self.vault.open || self.vault_picker.is_some() || self.export.is_some() {
            return;
        }
        let current = self.inspected_series().map(|s| s.key.clone());
        let dialog = viewer_modal("vault")
            .frame(modal_frame(ctx))
            .show(ctx, |ui| {
                let screen = ctx.content_rect();
                ui.set_width((screen.width() - 64.0).clamp(500.0, 950.0));
                dialog_title(
                    ui,
                    tr("Локальное хранилище", "Local storage"),
                    "Voxel Vault",
                );
                ScrollArea::vertical()
                    .max_height((screen.height() - 140.0).clamp(300.0, 660.0))
                    .auto_shrink([false, false])
                    .show(ui, |ui| self.vault.ui(ui, current.as_ref()))
                    .inner
            });
        if dialog.should_close() {
            self.vault.open = false;
            self.vault.clear_passwords();
        }
        match dialog.inner {
            Some(Action::Access {
                path,
                password,
                create,
                level,
            }) => {
                self.vault.loading = true;
                self.vault.status.clear();
                self.task(ctx, move || {
                    let result = if create {
                        crate::vault::Vault::create(&path, password.as_bytes(), level)
                    } else {
                        crate::vault::Vault::open(&path, password.as_bytes())
                    };
                    drop(password);
                    Message::VaultAccess(result.map(|vault| {
                        let info = crate::vault::ui::Inventory::read(&vault);
                        let path = vault.path.to_string_lossy().into_owned();
                        (Arc::new(std::sync::Mutex::new(vault)), info, path)
                    }))
                });
            }
            Some(Action::BrowseContainer(create)) => {
                self.choose(if create {
                    ImportSource::VaultFolder
                } else {
                    ImportSource::VaultFile
                });
                if self.picker.is_some() {
                    self.vault_picker = Some(VaultPicker::Path(create));
                }
            }
            Some(Action::ImportFiles) => {
                self.choose(ImportSource::Files);
                if self.picker.is_some() {
                    self.vault_picker = Some(VaultPicker::Import);
                }
            }
            Some(Action::ImportCurrent(study)) => {
                let import = current.and_then(|key| {
                    self.series_source(&key)
                        .and_then(|source| crate::vault::selected_import(source, key, study))
                });
                if let Some(import) = import {
                    self.vault_operation(ctx, crate::vault::ui::Operation::Import(import), false);
                } else {
                    self.vault.status = tr(
                        "Исходные файлы серии недоступны или серия уже в Vault",
                        "Source files unavailable or the series is already in Vault",
                    )
                    .into();
                }
            }
            Some(Action::Open(study, series)) if !self.loading => {
                if let Some(session) = &self.vault.session {
                    let source = Source::Vault {
                        session: Arc::downgrade(session),
                        study: study.clone(),
                        progress: Some(Arc::new(crate::vault::Progress::default())),
                    };
                    if let Source::Vault { progress, .. } = &source {
                        self.vault.progress = progress.clone();
                    }
                    self.load(
                        ctx,
                        source,
                        series.map(|series| SeriesKey { study, series }),
                        LoadDialog::Vault,
                        tr("Читаем исследование из Vault…", "Reading study from Vault…"),
                    );
                }
            }
            Some(Action::Export(study)) => {
                if let Some(session) = &self.vault.session {
                    self.begin_export(vec![crate::export::Study {
                        uid: study.clone(),
                        sources: vec![Source::Vault {
                            session: Arc::downgrade(session),
                            study,
                            progress: None,
                        }],
                    }]);
                }
            }
            Some(Action::Run(operation)) => self.vault_operation(ctx, operation, false),
            Some(Action::Lock) if !self.loading => self.lock_vault(ctx),
            _ => {}
        }
    }

    pub(super) fn vault_operation(
        &mut self,
        ctx: &Context,
        operation: crate::vault::ui::Operation,
        automatic: bool,
    ) {
        use crate::vault::ui::{Inventory, Operation};
        let Some(session) = self.vault.session.clone().filter(|_| !self.vault.busy()) else {
            return;
        };
        let progress = Arc::new(crate::vault::Progress::default());
        self.vault.progress = Some(progress.clone());
        self.vault.status.clear();
        self.task(ctx, move || {
            let mut vault = match session.lock() {
                Ok(vault) => vault,
                Err(_) => {
                    return Message::VaultDone(
                        None,
                        Err(anyhow::anyhow!("Vault task failed")),
                        automatic,
                    );
                }
            };
            let ok = |result: Result<()>| {
                result.map(|_| tr("Операция завершена", "Operation complete").to_owned())
            };
            let result = match operation {
                Operation::Import(import) => import.run(&mut vault, &progress).map(|report| {
                    let (added, duplicates, skipped) =
                        (report.added, report.duplicates, report.skipped);
                    localized_format!(
                        "Vault · добавлено: {added}, совпало: {duplicates}, пропущено: {skipped}",
                        "Vault · added: {added}, duplicates: {duplicates}, skipped: {skipped}"
                    )
                }),
                Operation::Delete(study) => ok(vault.remove_study(&study, &progress)),
                Operation::Verify => vault
                    .verify(&progress)
                    .map(|_| tr("Целостность подтверждена", "Integrity verified").into()),
                Operation::Compact => ok(vault.compact(&progress)),
                Operation::Compress(level) => ok(vault.set_compression(level, &progress)),
                Operation::Password(old, new) => {
                    ok(vault.change_password(old.as_bytes(), new.as_bytes()))
                }
            };
            Message::VaultDone(Some(Inventory::read(&vault)), result, automatic)
        });
    }

    pub(super) fn queue_vault_cache(&mut self, cache: Arc<CachedStudy>, series: Option<String>) {
        let Some(mut import) =
            crate::vault::automatic(self.vault.automatic, self.vault.session.is_some(), cache)
        else {
            return;
        };
        if let crate::vault::Import::Pacs {
            series: selected, ..
        } = &mut import
        {
            *selected = series;
        }
        if self.vault.pending.len() < 16 {
            self.vault.pending.push_back(import);
        } else {
            self.status = tr(
                "Очередь Vault заполнена. Сохраните из PACS-кэша вручную.",
                "Vault queue is full. Save from the PACS cache manually.",
            )
            .into();
            self.status_error = true;
        }
    }

    pub(super) fn lock_vault(&mut self, ctx: &Context) {
        if let Some(panel) = &self.export {
            panel.cancel_vault();
        }
        self.restore_grid_series(ctx);
        self.vault.clear();
        let keys: BTreeSet<_> = self.vault_opened.keys().cloned().collect();
        for key in &keys { self.measurements.forget_edits(key); }
        self.vault_opened.clear();
        self.recent
            .studies
            .retain(|entry| !keys.iter().any(|key| key.study == entry.series.study));
        self.recent
            .decoded
            .retain(|(series, _)| !keys.contains(&series.key));
        self.recent.slices.retain(|key, _| !keys.contains(key));
        self.recent
            .reconstructions
            .retain(|key, _| !keys.contains(key));
        self.measurements
            .annotations
            .retain(|key, _| !keys.contains(key));
        self.measurements
            .volume_rulers
            .retain(|key, _| !keys.contains(key));
        self.measurements.cancel();
        self.measurements.text_note = None;
        self.link = None;
        for pane in &mut self.comparison {
            if pane
                .as_ref()
                .is_some_and(|pane| keys.contains(&pane.series.key))
            {
                *pane = None;
            }
        }
        if self
            .primary
            .as_ref()
            .is_some_and(|series| keys.contains(&series.key))
        {
            self.generation += 1;
            self.primary = None;
            self.primary_from_pacs = false;
            self.source = SliceView::default();
            self.comparison = Default::default();
            self.volume = None;
            self.volume_error = None;
            self.requested_layout = None;
            self.restore_reconstruction = None;
            self.volume_pending = None;
            self.mpr = Default::default();
            self.vr_texture = None;
            self.vr_rendered = None;
            self.clear_segment_mask();
            self.layout = Layout::Source;
            self.enlarged = None;
            self.playing = false;
            self.volume_settings_open = false;
            self.crop_open = false;
            if let Some(VolumeRenderer::Wgpu { state, .. }) = &self.gpu {
                volume_wgpu::Renderer::release(state);
            }
        }
        if self.slot_series(self.source_focus).is_none() {
            self.source_focus = 0;
        }
        if self.layout == Layout::Source
            && self.enlarged.is_some_and(|slot| self.slot_series(slot).is_none())
        {
            self.enlarged = None;
        }
        #[cfg(not(target_os = "android"))]
        {
            // The RGBA cache is shared even when Vault was only a comparison.
            // Detached workers can finish against the old cache, never the new one.
            self.source_pixels = Default::default();
            self.residency.clear();
        }
        self.status = tr("Voxel Vault заблокирован", "Voxel Vault locked").into();
        self.status_error = false;
    }
}
