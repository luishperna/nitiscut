//! Presentation adapter built on Slint 1.x.
//!
//! Strictly decoupled from capture hardware (`nokhwa`, `cpal`), motion analysis,
//! and FFmpeg processes. All visual tokens are centralized in `ui/theme.slint`.

pub mod editor_vm;
pub mod export_vm;
pub mod record_vm;
pub mod timeline_vm;

use crossbeam_channel::Sender;
use editor_vm::build_inspector_state;
use export_vm::{ExportCommand, ExportViewModel};
use nitiscut_domain::{
    AspectRatio, CropFrame, DomainEvent, MotionState, OverlayContent, OverlayItem, OverlayPosition,
    PlaybackSpeed, TimecodeMs, VolumeLevel,
};
use nitiscut_editor::EditorSession;
use record_vm::{RecordCommand, RecordViewModel};
use slint::winit_030::{winit, EventResult, WinitWindowAccessor};
use slint::{ComponentHandle, Image, Model, ModelRc, SharedString, Timer, TimerMode, VecModel};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;
use timeline_vm::{build_timeline_snapshot, TimelineSnapshot};

thread_local! {
    static CLIP_FILMSTRIPS: RefCell<HashMap<PathBuf, Image>> = RefCell::new(HashMap::new());
    static PIP_FRAMES: RefCell<HashMap<PathBuf, Image>> = RefCell::new(HashMap::new());
    static STATIC_OVERLAY_IMAGES: RefCell<HashMap<PathBuf, Image>> = RefCell::new(HashMap::new());
}

/// Registers a decoded horizontal filmstrip thumbnail for a base video clip path.
pub fn register_clip_filmstrip(path: PathBuf, image: Image) {
    CLIP_FILMSTRIPS.with(|cache| {
        cache.borrow_mut().insert(path, image);
    });
}

/// Registers the latest decoded video frame for a PiP overlay source path.
pub fn register_pip_frame(path: PathBuf, image: Image) {
    PIP_FRAMES.with(|cache| {
        cache.borrow_mut().insert(path, image);
    });
}

/// Updates a single PiP overlay's frame in-place inside `MainWindow::viewport_overlays`
/// without rebuilding the Slint `VecModel` (preserves active drags and 24fps smoothness).
pub fn update_pip_viewport_frame(window: &MainWindow, ui_index: i32, image: Image) {
    let model = window.get_viewport_overlays();
    if let Some(vec_model) = model
        .as_any()
        .downcast_ref::<VecModel<ViewportOverlayItem>>()
    {
        for row in 0..vec_model.row_count() {
            if let Some(mut item) = vec_model.row_data(row) {
                if item.ui_index == ui_index {
                    item.image = image;
                    item.has_image = true;
                    vec_model.set_row_data(row, item);
                    break;
                }
            }
        }
    }
}

fn cached_static_image(path: &Path) -> Option<Image> {
    STATIC_OVERLAY_IMAGES.with(|cache| {
        let mut map = cache.borrow_mut();
        if let Some(img) = map.get(path) {
            return Some(img.clone());
        }
        if let Ok(img) = Image::load_from_path(path) {
            map.insert(path.to_path_buf(), img.clone());
            return Some(img);
        }
        None
    })
}

fn sync_vec_model_in_place<T: Clone + 'static>(
    existing: &ModelRc<T>,
    items: Vec<T>,
    replace: impl FnOnce(ModelRc<T>),
) {
    if let Some(vec_model) = existing.as_any().downcast_ref::<VecModel<T>>() {
        if vec_model.row_count() == items.len() {
            for (i, item) in items.into_iter().enumerate() {
                vec_model.set_row_data(i, item);
            }
            return;
        }
    }
    replace(ModelRc::new(VecModel::from(items)));
}

#[allow(
    unsafe_code,
    clippy::unwrap_used,
    clippy::expect_used,
    missing_debug_implementations
)]
mod generated {
    slint::include_modules!();
}

pub use generated::{
    AudioClipItem, CameraProfileItem, MainWindow, OverlayTrackItem, ProjectCardItem, Theme,
    TimelineClipItem, ViewportOverlayItem,
};

/// Errors emitted by the Slint presentation layer.
#[derive(Debug, thiserror::Error)]
pub enum UiError {
    /// Failure originating from the Slint runtime or windowing backend.
    #[error("slint platform error: {0}")]
    Platform(#[from] slint::PlatformError),
}

/// Pushes a [`TimelineSnapshot`] into a [`MainWindow`]'s Slint models.
///
/// Updates existing `VecModel`s in-place whenever row counts match so Slint preserves
/// active `TouchArea` pointer grabs during timeline and viewport drag-and-drop.
pub fn apply_timeline_snapshot(window: &MainWindow, snap: &TimelineSnapshot) {
    let base_items: Vec<TimelineClipItem> = snap
        .base_clips
        .iter()
        .map(|c| {
            let thumb = CLIP_FILMSTRIPS.with(|cache| cache.borrow().get(&c.source_path).cloned());
            let (has_thumbnail, thumbnail) = match thumb {
                Some(img) => (true, img),
                None => (false, Image::default()),
            };
            TimelineClipItem {
                index: c.index,
                label: SharedString::from(c.label.as_str()),
                duration_label: SharedString::from(c.duration_label.as_str()),
                speed_label: SharedString::from(c.speed_label.as_str()),
                muted: c.muted,
                selected: c.selected,
                start_fraction: c.start_fraction,
                width_fraction: c.width_fraction,
                has_thumbnail,
                thumbnail,
            }
        })
        .collect();

    let overlay_items: Vec<OverlayTrackItem> = snap
        .overlay_tracks
        .iter()
        .map(|o| OverlayTrackItem {
            index: o.index,
            layer_name: SharedString::from(o.layer_name.as_str()),
            item_label: SharedString::from(o.item_label.as_str()),
            start_fraction: o.start_fraction,
            width_fraction: o.width_fraction,
            selected: o.selected,
            visible: o.visible,
            locked: o.locked,
        })
        .collect();

    let viewport_overlay_items: Vec<ViewportOverlayItem> = snap
        .viewport_overlays
        .iter()
        .map(|o| {
            let (has_image, image) = match (o.kind, &o.media_path) {
                (1, Some(path)) => match cached_static_image(path) {
                    Some(img) => (true, img),
                    None => (false, Image::default()),
                },
                (2, Some(path)) => {
                    let pip_img = PIP_FRAMES.with(|cache| cache.borrow().get(path).cloned());
                    match pip_img {
                        Some(img) => (true, img),
                        None => (false, Image::default()),
                    }
                }
                _ => (false, Image::default()),
            };
            ViewportOverlayItem {
                ui_index: o.ui_index,
                kind: o.kind,
                text: SharedString::from(o.text.as_str()),
                font_size: o.font_size,
                image,
                has_image,
                start_fraction: o.start_fraction,
                end_fraction: o.end_fraction,
                x_norm: o.x_norm,
                y_norm: o.y_norm,
                scale: o.scale,
                selected: o.selected,
                visible: o.visible,
                locked: o.locked,
            }
        })
        .collect();

    let audio_items: Vec<AudioClipItem> = snap
        .audio_clips
        .iter()
        .map(|a| AudioClipItem {
            index: a.index,
            label: SharedString::from(a.label.as_str()),
            duration_label: SharedString::from(a.duration_label.as_str()),
            is_voiceover: a.is_voiceover,
            muted: a.muted,
            selected: a.selected,
            start_fraction: a.start_fraction,
            width_fraction: a.width_fraction,
        })
        .collect();

    let ruler_ticks: Vec<SharedString> = snap
        .ruler_ticks
        .iter()
        .map(|t| SharedString::from(t.as_str()))
        .collect();

    sync_vec_model_in_place(&window.get_base_clips(), base_items, |m| {
        window.set_base_clips(m);
    });
    sync_vec_model_in_place(&window.get_overlay_tracks(), overlay_items, |m| {
        window.set_overlay_tracks(m);
    });
    sync_vec_model_in_place(
        &window.get_viewport_overlays(),
        viewport_overlay_items,
        |m| {
            window.set_viewport_overlays(m);
        },
    );
    sync_vec_model_in_place(&window.get_audio_clips(), audio_items, |m| {
        window.set_audio_clips(m);
    });
    sync_vec_model_in_place(&window.get_ruler_ticks(), ruler_ticks, |m| {
        window.set_ruler_ticks(m);
    });
    window.set_base_track_visible(snap.base_track_visible);
    window.set_base_track_locked(snap.base_track_locked);
    window.set_audio_track_locked(snap.audio_track_locked);
    window.set_playhead_fraction(snap.playhead_fraction);
    window.set_total_duration_label(SharedString::from(snap.total_duration_label.as_str()));
    window.set_timeline_duration_secs(snap.display_duration_secs);
    window.set_timecode(SharedString::from(snap.playhead_timecode.as_str()));
}

/// Syncs both the timeline models and the contextual/batch inspector from an [`EditorSession`].
pub fn sync_editor_ui(window: &MainWindow, session: &EditorSession, export_vm: &ExportViewModel) {
    let snap = build_timeline_snapshot(session);
    apply_timeline_snapshot(window, &snap);

    let insp = build_inspector_state(session);
    window.set_selected_count(insp.selected_count);
    window.set_clip_speed_label(SharedString::from(insp.speed_label));
    window.set_clip_speed_value(insp.speed_value);
    window.set_clip_zoom_label(SharedString::from(insp.zoom_label));
    window.set_clip_aspect_vertical(insp.aspect_is_vertical);
    window.set_clip_muted(insp.clip_muted);
    window.set_clip_volume_value(insp.volume_value);
    window.set_clip_volume_label(SharedString::from(insp.volume_label));
    window.set_has_selected_overlay(insp.has_selected_overlay);
    window.set_selected_overlay_kind(insp.selected_overlay_kind);
    window.set_selected_overlay_layer_name(SharedString::from(insp.selected_overlay_layer_name));
    if window.get_selected_overlay_text().as_str() != insp.selected_overlay_text {
        window.set_selected_overlay_text(SharedString::from(insp.selected_overlay_text));
    }
    window.set_selected_overlay_font_size_label(SharedString::from(
        insp.selected_overlay_font_size_label,
    ));
    window.set_selected_overlay_duration_label(SharedString::from(
        insp.selected_overlay_duration_label,
    ));
    window.set_selected_overlay_scale_label(SharedString::from(insp.selected_overlay_scale_label));
    window.set_selected_overlay_pos_label(SharedString::from(insp.selected_overlay_pos_label));
    window.set_has_selected_audio(insp.has_selected_audio);
    window.set_selected_audio_label(SharedString::from(insp.selected_audio_label));
    window
        .set_selected_audio_duration_label(SharedString::from(insp.selected_audio_duration_label));
    window.set_can_undo(insp.can_undo);
    window.set_can_redo(insp.can_redo);
    window.set_export_strategy_hint(SharedString::from(
        export_vm.strategy_hint(session.timeline()),
    ));

    let playhead_ms = session.playhead().as_u64();
    let active_clip = {
        let clips = session.timeline().base_track.clips();
        let placements = session.timeline().base_track.placements();
        clips
            .iter()
            .zip(placements.iter())
            .enumerate()
            .find(|(idx, (_, p))| playhead_ms < p.end_ms || idx + 1 == clips.len())
            .map(|(_, (c, _))| c)
            .or_else(|| clips.first())
    };
    let clip_label = active_clip
        .and_then(|c| c.source_path.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let is_vertical =
        active_clip.is_some_and(|c| c.crop.aspect_ratio() == AspectRatio::Vertical9x16);
    let active_zoom = active_clip.map(|c| c.crop.zoom()).unwrap_or(1.0);
    let active_pan_x = active_clip.map(|c| c.crop.pan_x()).unwrap_or(0.0);
    let active_pan_y = active_clip.map(|c| c.crop.pan_y()).unwrap_or(0.0);
    window.set_editor_clip_label(SharedString::from(clip_label));
    window.set_editor_aspect_vertical(is_vertical);
    window.set_clip_zoom_value(active_zoom);
    window.set_clip_pan_x(active_pan_x);
    window.set_clip_pan_y(active_pan_y);
    window.set_recorded_takes_count(session.timeline().base_track.len() as i32);
    if session.timeline().base_track.is_empty() {
        window.set_has_editor_frame(false);
    }
}

fn active_clip_id_at_playhead(ed: &EditorSession) -> Option<nitiscut_domain::ClipId> {
    let playhead_ms = ed.playhead().as_u64();
    let clips = ed.timeline().base_track.clips();
    let placements = ed.timeline().base_track.placements();
    clips
        .iter()
        .zip(placements.iter())
        .enumerate()
        .find(|(idx, (_, p))| playhead_ms < p.end_ms || idx + 1 == clips.len())
        .map(|(_, (c, _))| c.id)
        .or_else(|| clips.first().map(|c| c.id))
}

fn notify_player_preview(
    window: &MainWindow,
    ed: &EditorSession,
    tx: &Option<Sender<ExportCommand>>,
) {
    let Some(sender) = tx else {
        return;
    };
    if ed.timeline().base_track.is_empty() {
        window.set_has_editor_frame(false);
        window.set_is_playing(false);
        let _ = sender.try_send(ExportCommand::StopPlayback);
    } else {
        let _ = sender.try_send(ExportCommand::SeekPreview {
            timeline: ed.timeline().clone(),
            position_ms: ed.playhead().as_u64(),
        });
    }
}

fn sync_record_vm(window: &MainWindow, vm: &RecordViewModel) {
    let (status_kind, status_label) = vm.status_badge();
    window.set_is_recording(vm.is_recording);
    window.set_mic_enabled(vm.mic_enabled);
    window.set_motion_auto_cut(vm.motion_auto_cut);
    window.set_motion_threshold(vm.motion_config.sensitivity);
    window.set_status_kind(status_kind);
    window.set_status_label(SharedString::from(status_label));
    window.set_profile_badge(SharedString::from(vm.profile_badge()));
    window.set_sensitivity_label(SharedString::from(vm.sensitivity_label()));
    window.set_pre_roll_label(SharedString::from(vm.pre_roll_label()));
    window.set_post_roll_label(SharedString::from(vm.post_roll_label()));
}

/// Wires Record mode UI callbacks to a local [`RecordViewModel`] and optional command channel.
pub fn wire_record_controls(window: &MainWindow, command_tx: Option<Sender<RecordCommand>>) {
    let vm = Rc::new(RefCell::new(RecordViewModel::default()));
    sync_record_vm(window, &vm.borrow());

    {
        let vm = Rc::clone(&vm);
        let weak = window.as_weak();
        let tx = command_tx.clone();
        window.on_toggle_recording(move || {
            let mut state = vm.borrow_mut();
            state.is_recording = !state.is_recording;
            state.motion_state = if state.is_recording {
                MotionState::Recording
            } else {
                MotionState::Standby
            };
            if let Some(win) = weak.upgrade() {
                sync_record_vm(&win, &state);
            }
            if let Some(sender) = &tx {
                let _ = sender.try_send(RecordCommand::ToggleRecording);
            }
        });
    }

    {
        let vm = Rc::clone(&vm);
        let tx = command_tx.clone();
        window.on_toggle_mic(move |enabled| {
            vm.borrow_mut().mic_enabled = enabled;
            if let Some(sender) = &tx {
                let _ = sender.try_send(RecordCommand::SetMicEnabled(enabled));
            }
        });
    }

    {
        let vm = Rc::clone(&vm);
        let tx = command_tx.clone();
        window.on_toggle_motion_auto_cut(move |enabled| {
            vm.borrow_mut().motion_auto_cut = enabled;
            if let Some(sender) = &tx {
                let _ = sender.try_send(RecordCommand::SetMotionAutoCut(enabled));
            }
        });
    }

    {
        let vm = Rc::clone(&vm);
        let tx = command_tx.clone();
        window.on_select_profile(move |idx| {
            vm.borrow_mut().profile_index = idx;
            if let Some(sender) = &tx {
                let _ = sender.try_send(RecordCommand::SelectProfileIndex(idx.max(0) as usize));
            }
        });
    }

    {
        let tx = command_tx.clone();
        window.on_select_camera_device(move |idx| {
            if let Some(sender) = &tx {
                let _ = sender.try_send(RecordCommand::SelectCameraDevice(idx.max(0) as usize));
            }
        });
    }

    {
        let tx = command_tx.clone();
        window.on_select_mic_device(move |idx| {
            if let Some(sender) = &tx {
                let _ = sender.try_send(RecordCommand::SelectMicDevice(idx.max(0) as usize));
            }
        });
    }

    {
        let vm = Rc::clone(&vm);
        let weak = window.as_weak();
        let tx = command_tx.clone();
        window.on_adjust_sensitivity(move |delta| {
            let mut state = vm.borrow_mut();
            state.step_sensitivity(delta);
            if let Some(win) = weak.upgrade() {
                sync_record_vm(&win, &state);
            }
            if let Some(sender) = &tx {
                let _ = sender.try_send(RecordCommand::UpdateMotionConfig(state.motion_config));
            }
        });
    }

    {
        let vm = Rc::clone(&vm);
        let weak = window.as_weak();
        let tx = command_tx.clone();
        window.on_adjust_pre_roll(move |delta| {
            let mut state = vm.borrow_mut();
            state.step_pre_roll(delta);
            if let Some(win) = weak.upgrade() {
                sync_record_vm(&win, &state);
            }
            if let Some(sender) = &tx {
                let _ = sender.try_send(RecordCommand::UpdateMotionConfig(state.motion_config));
            }
        });
    }

    {
        let vm = Rc::clone(&vm);
        let weak = window.as_weak();
        let tx = command_tx;
        window.on_adjust_post_roll(move |delta| {
            let mut state = vm.borrow_mut();
            state.step_post_roll(delta);
            if let Some(win) = weak.upgrade() {
                sync_record_vm(&win, &state);
            }
            if let Some(sender) = &tx {
                let _ = sender.try_send(RecordCommand::UpdateMotionConfig(state.motion_config));
            }
        });
    }
}

/// Wires Edit mode (RF01, RF03–RF08, RF10) and Export Modal callbacks onto a shared [`EditorSession`].
pub fn wire_editor_and_export_controls(
    window: &MainWindow,
    session: Rc<RefCell<EditorSession>>,
    export_tx: Option<Sender<ExportCommand>>,
) {
    let export_vm = Rc::new(RefCell::new(ExportViewModel::default()));
    let countdown_timer = Rc::new(Timer::default());
    sync_editor_ui(window, &session.borrow(), &export_vm.borrow());

    // Seek playhead + request exact preview frame from editor player
    {
        let session = Rc::clone(&session);
        let export_vm = Rc::clone(&export_vm);
        let weak = window.as_weak();
        let tx = export_tx.clone();
        window.on_seek_fraction(move |frac| {
            let mut ed = session.borrow_mut();
            let (display_ms, _) = ed.timeline().ruler_scale_ms();
            let raw_target_ms =
                (display_ms as f64 * f64::from(frac.clamp(0.0, 1.0))).round() as u64;
            ed.seek(TimecodeMs::new(raw_target_ms));
            let clamped_ms = ed.playhead().as_u64();
            if let Some(win) = weak.upgrade() {
                sync_editor_ui(&win, &ed, &export_vm.borrow());
            }
            if let Some(sender) = &tx {
                let _ = sender.try_send(ExportCommand::SeekPreview {
                    timeline: ed.timeline().clone(),
                    position_ms: clamped_ms,
                });
            }
        });
    }

    // Seek playhead from editable timecode input (HH:MM:SS:FF, HH:MM:SS, MM:SS, or seconds)
    {
        let session = Rc::clone(&session);
        let export_vm = Rc::clone(&export_vm);
        let weak = window.as_weak();
        let tx = export_tx.clone();
        window.on_seek_timecode(move |raw| {
            let mut ed = session.borrow_mut();
            if let Some(target_ms) = parse_timecode_input(raw.as_str(), 30) {
                ed.seek(TimecodeMs::new(target_ms));
            }
            let clamped_ms = ed.playhead().as_u64();
            if let Some(win) = weak.upgrade() {
                sync_editor_ui(&win, &ed, &export_vm.borrow());
            }
            if let Some(sender) = &tx {
                let _ = sender.try_send(ExportCommand::SeekPreview {
                    timeline: ed.timeline().clone(),
                    position_ms: clamped_ms,
                });
            }
        });
    }

    // Step playhead forward or backward by exact frames (30fps)
    {
        let session = Rc::clone(&session);
        let export_vm = Rc::clone(&export_vm);
        let weak = window.as_weak();
        let tx = export_tx.clone();
        window.on_step_frame(move |delta| {
            let mut ed = session.borrow_mut();
            let target_ms = ed.seek_frames(delta, 30).as_u64();
            if let Some(win) = weak.upgrade() {
                sync_editor_ui(&win, &ed, &export_vm.borrow());
            }
            if let Some(sender) = &tx {
                let _ = sender.try_send(ExportCommand::SeekPreview {
                    timeline: ed.timeline().clone(),
                    position_ms: target_ms,
                });
            }
        });
    }

    // Jump playhead to the start of the previous take
    {
        let session = Rc::clone(&session);
        let export_vm = Rc::clone(&export_vm);
        let weak = window.as_weak();
        let tx = export_tx.clone();
        window.on_prev_take_clicked(move || {
            let mut ed = session.borrow_mut();
            let target_ms = ed.seek_previous_take().as_u64();
            if let Some(win) = weak.upgrade() {
                sync_editor_ui(&win, &ed, &export_vm.borrow());
            }
            if let Some(sender) = &tx {
                let _ = sender.try_send(ExportCommand::SeekPreview {
                    timeline: ed.timeline().clone(),
                    position_ms: target_ms,
                });
            }
        });
    }

    // Jump playhead to the start of the next take
    {
        let session = Rc::clone(&session);
        let export_vm = Rc::clone(&export_vm);
        let weak = window.as_weak();
        let tx = export_tx.clone();
        window.on_next_take_clicked(move || {
            let mut ed = session.borrow_mut();
            let target_ms = ed.seek_next_take().as_u64();
            if let Some(win) = weak.upgrade() {
                sync_editor_ui(&win, &ed, &export_vm.borrow());
            }
            if let Some(sender) = &tx {
                let _ = sender.try_send(ExportCommand::SeekPreview {
                    timeline: ed.timeline().clone(),
                    position_ms: target_ms,
                });
            }
        });
    }

    // Switch project orientation (16:9 Horizontal vs 9:16 Vertical) from the Edit toolbar
    {
        let session = Rc::clone(&session);
        let export_vm = Rc::clone(&export_vm);
        let weak = window.as_weak();
        let tx = export_tx.clone();
        window.on_set_orientation_vertical(move |vertical| {
            let aspect = if vertical {
                AspectRatio::Vertical9x16
            } else {
                AspectRatio::Landscape16x9
            };
            {
                let mut evm = export_vm.borrow_mut();
                let prefer_30fps = evm.preset_index % 2 == 1;
                if vertical && evm.preset_index < 4 {
                    evm.preset_index = if prefer_30fps { 5 } else { 4 };
                } else if !vertical && evm.preset_index >= 4 {
                    evm.preset_index = if prefer_30fps { 1 } else { 0 };
                }
            }
            let mut ed = session.borrow_mut();
            let _ = ed.set_all_clips_aspect_ratio(aspect);
            if let Some(win) = weak.upgrade() {
                let evm = export_vm.borrow();
                win.set_export_preset_index(evm.preset_index);
                sync_editor_ui(&win, &ed, &evm);
                notify_player_preview(&win, &ed, &tx);
            }
        });
    }

    // Select active video clip at the playhead (triggered by clicking the video in the preview canvas)
    {
        let session = Rc::clone(&session);
        let export_vm = Rc::clone(&export_vm);
        let weak = window.as_weak();
        window.on_select_active_clip(move || {
            let mut ed = session.borrow_mut();
            if let Some(clip_id) = active_clip_id_at_playhead(&ed) {
                if ed.select_clip(clip_id).is_ok() {
                    if let Some(win) = weak.upgrade() {
                        win.set_inspector_open(true);
                        sync_editor_ui(&win, &ed, &export_vm.borrow());
                    }
                }
            }
        });
    }

    // Select clip by index with optional Ctrl (toggle) or Shift (range) multi-selection (RF03, RF04)
    {
        let session = Rc::clone(&session);
        let export_vm = Rc::clone(&export_vm);
        let weak = window.as_weak();
        window.on_clip_clicked(move |idx, ctrl, shift| {
            if idx < 0 {
                return;
            }
            let mut ed = session.borrow_mut();
            let index = idx as usize;
            let changed = if shift {
                ed.select_clip_range(index).is_ok()
            } else if let Some(clip_id) = ed.timeline().base_track.clips().get(index).map(|c| c.id)
            {
                if ctrl {
                    ed.toggle_clip_selection(clip_id).is_ok()
                } else {
                    ed.select_clip(clip_id).is_ok()
                }
            } else {
                false
            };
            if changed {
                if let Some(win) = weak.upgrade() {
                    sync_editor_ui(&win, &ed, &export_vm.borrow());
                }
            }
        });
    }

    // Resolve magnetic drop target slot during smooth clip drag (read-only, no model mutation)
    {
        let session = Rc::clone(&session);
        window.on_resolve_drop_index(move |from_idx, frac| {
            if from_idx < 0 {
                return from_idx;
            }
            let from = from_idx as usize;
            let ed = session.borrow();
            let clip_count = ed.timeline().base_track.len();
            if clip_count < 2 || from >= clip_count {
                return from_idx;
            }
            let (display_ms, _) = ed.timeline().ruler_scale_ms();
            let target_ms = (display_ms as f64 * f64::from(frac.clamp(0.0, 1.0))).round() as u64;
            let placements = ed.timeline().base_track.placements();

            for (i, p) in placements.iter().enumerate() {
                if target_ms < p.end_ms {
                    let mid = p.start_ms + (p.end_ms.saturating_sub(p.start_ms)) / 2;
                    let slot = if i > from {
                        if target_ms >= mid {
                            i
                        } else {
                            i.saturating_sub(1)
                        }
                    } else if i < from {
                        if target_ms <= mid {
                            i
                        } else {
                            (i + 1).min(clip_count - 1)
                        }
                    } else {
                        from
                    };
                    return slot as i32;
                }
            }
            (clip_count - 1) as i32
        });
    }

    // Commit magnetic clip reorder on drop (RF01 — single clean Undo/Redo entry)
    {
        let session = Rc::clone(&session);
        let export_vm = Rc::clone(&export_vm);
        let weak = window.as_weak();
        let tx = export_tx.clone();
        window.on_clip_reordered(move |from_idx, to_idx| {
            if from_idx < 0 || to_idx < 0 || from_idx == to_idx {
                return;
            }
            let mut ed = session.borrow_mut();
            if ed.move_clip(from_idx as usize, to_idx as usize).is_ok() {
                if let Some(win) = weak.upgrade() {
                    sync_editor_ui(&win, &ed, &export_vm.borrow());
                    notify_player_preview(&win, &ed, &tx);
                }
            }
        });
    }

    // Trim left edge of a base track clip (RF01 auto-ripple)
    {
        let session = Rc::clone(&session);
        let export_vm = Rc::clone(&export_vm);
        let weak = window.as_weak();
        let tx = export_tx.clone();
        window.on_clip_trim_start(move |idx, delta_frac| {
            if idx < 0 {
                return;
            }
            let mut ed = session.borrow_mut();
            let (display_ms, _) = ed.timeline().ruler_scale_ms();
            let delta_ms = (display_ms as f64 * f64::from(delta_frac)).round() as i64;
            if delta_ms != 0 && ed.trim_clip_start(idx as usize, delta_ms).is_ok() {
                if let Some(win) = weak.upgrade() {
                    sync_editor_ui(&win, &ed, &export_vm.borrow());
                    notify_player_preview(&win, &ed, &tx);
                }
            }
        });
    }

    // Trim right edge of a base track clip (RF01 auto-ripple)
    {
        let session = Rc::clone(&session);
        let export_vm = Rc::clone(&export_vm);
        let weak = window.as_weak();
        let tx = export_tx.clone();
        window.on_clip_trim_end(move |idx, delta_frac| {
            if idx < 0 {
                return;
            }
            let mut ed = session.borrow_mut();
            let (display_ms, _) = ed.timeline().ruler_scale_ms();
            let delta_ms = (display_ms as f64 * f64::from(delta_frac)).round() as i64;
            if delta_ms != 0 && ed.trim_clip_end(idx as usize, delta_ms).is_ok() {
                if let Some(win) = weak.upgrade() {
                    sync_editor_ui(&win, &ed, &export_vm.borrow());
                    notify_player_preview(&win, &ed, &tx);
                }
            }
        });
    }

    // Select all clips (Ctrl+A, RF04)
    {
        let session = Rc::clone(&session);
        let export_vm = Rc::clone(&export_vm);
        let weak = window.as_weak();
        window.on_select_all_clips(move || {
            let mut ed = session.borrow_mut();
            ed.select_all_clips();
            if let Some(win) = weak.upgrade() {
                sync_editor_ui(&win, &ed, &export_vm.borrow());
            }
        });
    }

    // Split at playhead (selected overlay, selected audio clip, or base video clip, RF01, RF05, RF06, RF08)
    {
        let session = Rc::clone(&session);
        let export_vm = Rc::clone(&export_vm);
        let weak = window.as_weak();
        let tx = export_tx.clone();
        window.on_split_clicked(move || {
            let mut ed = session.borrow_mut();
            let split_ok = if ed.selected_overlay().is_some() {
                ed.split_selected_overlay_at_playhead().is_ok()
            } else if ed.selected_audio_clip_id().is_some() {
                ed.split_selected_audio_at_playhead().is_ok()
            } else {
                ed.split_at_playhead().is_ok()
            };
            if split_ok {
                if let Some(win) = weak.upgrade() {
                    sync_editor_ui(&win, &ed, &export_vm.borrow());
                    notify_player_preview(&win, &ed, &tx);
                }
            }
        });
    }

    // Merge 2+ selected takes into a single clip (instant in-memory if contiguous same source, else FFmpeg concat)
    {
        let session = Rc::clone(&session);
        let export_vm = Rc::clone(&export_vm);
        let weak = window.as_weak();
        let tx = export_tx.clone();
        window.on_merge_clicked(move || {
            let mut ed = session.borrow_mut();
            match ed.try_merge_selected_clips_in_memory() {
                Ok(Some(_)) => {
                    if let Some(win) = weak.upgrade() {
                        sync_editor_ui(&win, &ed, &export_vm.borrow());
                        notify_player_preview(&win, &ed, &tx);
                    }
                }
                Ok(None) => {
                    let clips = ed.selected_clips_in_order();
                    if clips.len() < 2 {
                        return;
                    }
                    let clip_ids = clips.iter().map(|c| c.id).collect();
                    if let Some(sender) = &tx {
                        if let Some(win) = weak.upgrade() {
                            win.set_is_merging(true);
                        }
                        let _ = sender.try_send(ExportCommand::MergeClips { clips, clip_ids });
                    }
                }
                Err(_) => {}
            }
        });
    }

    // Delete selected clips or selected audio clip (RF01, RF03, RF04, RF08)
    {
        let session = Rc::clone(&session);
        let export_vm = Rc::clone(&export_vm);
        let weak = window.as_weak();
        let tx = export_tx.clone();
        window.on_delete_selected_clips(move || {
            let mut ed = session.borrow_mut();
            let deleted_ok = if ed.selected_audio_clip_id().is_some() {
                ed.remove_selected_audio_clip().is_ok()
            } else {
                ed.delete_selected_clips().is_ok()
            };
            if deleted_ok {
                if let Some(win) = weak.upgrade() {
                    sync_editor_ui(&win, &ed, &export_vm.borrow());
                    notify_player_preview(&win, &ed, &tx);
                }
            }
        });
    }

    // Speed (RF03, RF04, RF05)
    {
        let session = Rc::clone(&session);
        let export_vm = Rc::clone(&export_vm);
        let weak = window.as_weak();
        let tx = export_tx.clone();
        window.on_set_clip_speed(move |speed_val| {
            if let Ok(speed) = PlaybackSpeed::new(speed_val) {
                let mut ed = session.borrow_mut();
                if ed.set_selected_speed(speed).is_ok() {
                    if let Some(win) = weak.upgrade() {
                        sync_editor_ui(&win, &ed, &export_vm.borrow());
                        notify_player_preview(&win, &ed, &tx);
                    }
                }
            }
        });
    }

    // Aspect ratio 16:9 / 9:16 (RF05)
    {
        let session = Rc::clone(&session);
        let export_vm = Rc::clone(&export_vm);
        let weak = window.as_weak();
        let tx = export_tx.clone();
        window.on_set_clip_aspect_vertical(move |vertical| {
            let mut ed = session.borrow_mut();
            let current = build_inspector_state(&ed);
            let aspect = if vertical {
                AspectRatio::Vertical9x16
            } else {
                AspectRatio::Landscape16x9
            };
            if let Ok(crop) =
                CropFrame::new(current.zoom_value, current.pan_x, current.pan_y, aspect)
            {
                if ed.set_selected_crop(crop).is_ok() {
                    if let Some(win) = weak.upgrade() {
                        sync_editor_ui(&win, &ed, &export_vm.borrow());
                        notify_player_preview(&win, &ed, &tx);
                    }
                }
            }
        });
    }

    // Zoom stepper (RF05)
    {
        let session = Rc::clone(&session);
        let export_vm = Rc::clone(&export_vm);
        let weak = window.as_weak();
        window.on_adjust_clip_zoom(move |delta| {
            let mut ed = session.borrow_mut();
            let current = build_inspector_state(&ed);
            let next_zoom = (current.zoom_value + (delta as f32) * 0.25).clamp(1.0, 5.0);
            let aspect = if current.aspect_is_vertical {
                AspectRatio::Vertical9x16
            } else {
                AspectRatio::Landscape16x9
            };
            if let Ok(crop) = CropFrame::new(next_zoom, current.pan_x, current.pan_y, aspect) {
                if ed.set_selected_crop(crop).is_ok() {
                    if let Some(win) = weak.upgrade() {
                        sync_editor_ui(&win, &ed, &export_vm.borrow());
                    }
                }
            }
        });
    }

    // Framing pan drag in Viewport (GPU-native, zero FFmpeg respawn)
    {
        let session = Rc::clone(&session);
        let export_vm = Rc::clone(&export_vm);
        let weak = window.as_weak();
        window.on_clip_pan_adjusted(move |dx, dy| {
            let mut ed = session.borrow_mut();
            if ed.selection().is_empty() {
                if let Some(active_id) = active_clip_id_at_playhead(&ed) {
                    let _ = ed.select_clip(active_id);
                }
            }
            let current = build_inspector_state(&ed);
            let next_pan_x = (current.pan_x + dx).clamp(-1.0, 1.0);
            let next_pan_y = (current.pan_y + dy).clamp(-1.0, 1.0);
            let aspect = if current.aspect_is_vertical {
                AspectRatio::Vertical9x16
            } else {
                AspectRatio::Landscape16x9
            };
            if let Ok(crop) = CropFrame::new(current.zoom_value, next_pan_x, next_pan_y, aspect) {
                if ed.set_selected_crop(crop).is_ok() {
                    if let Some(win) = weak.upgrade() {
                        sync_editor_ui(&win, &ed, &export_vm.borrow());
                    }
                }
            }
        });
    }

    // Clip or selected audio mute toggle (RF03, RF05, RF08)
    {
        let session = Rc::clone(&session);
        let export_vm = Rc::clone(&export_vm);
        let weak = window.as_weak();
        let tx = export_tx.clone();
        window.on_toggle_clip_muted(move || {
            let mut ed = session.borrow_mut();
            let next = !build_inspector_state(&ed).clip_muted;
            let updated = if ed.selected_audio_clip_id().is_some() {
                ed.set_selected_audio_muted(next).is_ok()
            } else {
                ed.set_selected_muted(next).is_ok()
            };
            if updated {
                if let Some(win) = weak.upgrade() {
                    sync_editor_ui(&win, &ed, &export_vm.borrow());
                    notify_player_preview(&win, &ed, &tx);
                }
            }
        });
    }

    // Clip or selected audio volume stepper & direct slider (RF03, RF05, RF08)
    {
        let session = Rc::clone(&session);
        let export_vm = Rc::clone(&export_vm);
        let weak = window.as_weak();
        let tx = export_tx.clone();
        window.on_adjust_clip_volume(move |delta| {
            let mut ed = session.borrow_mut();
            let current = build_inspector_state(&ed);
            if current.clip_muted {
                return;
            }
            let next_vol = (current.volume_value + (delta as f32) * 0.1).clamp(0.0, 2.0);
            if let Ok(vol) = VolumeLevel::new(next_vol) {
                let updated = if ed.selected_audio_clip_id().is_some() {
                    ed.set_selected_audio_volume(vol).is_ok()
                } else {
                    ed.set_selected_volume(vol).is_ok()
                };
                if updated {
                    if let Some(win) = weak.upgrade() {
                        sync_editor_ui(&win, &ed, &export_vm.borrow());
                        notify_player_preview(&win, &ed, &tx);
                    }
                }
            }
        });
    }

    {
        let session = Rc::clone(&session);
        let export_vm = Rc::clone(&export_vm);
        let weak = window.as_weak();
        let tx = export_tx.clone();
        window.on_set_clip_volume(move |raw_vol| {
            let mut ed = session.borrow_mut();
            let current = build_inspector_state(&ed);
            if current.clip_muted {
                return;
            }
            if let Ok(vol) = VolumeLevel::new(raw_vol.clamp(0.0, 2.0)) {
                let updated = if ed.selected_audio_clip_id().is_some() {
                    ed.set_selected_audio_volume(vol).is_ok()
                } else {
                    ed.set_selected_volume(vol).is_ok()
                };
                if updated {
                    if let Some(win) = weak.upgrade() {
                        sync_editor_ui(&win, &ed, &export_vm.borrow());
                        notify_player_preview(&win, &ed, &tx);
                    }
                }
            }
        });
    }

    // Clip zoom direct slider / viewport corner handles / Ctrl+Scroll (GPU-native, zero FFmpeg respawn)
    {
        let session = Rc::clone(&session);
        let export_vm = Rc::clone(&export_vm);
        let weak = window.as_weak();
        window.on_set_clip_zoom(move |raw_zoom| {
            let mut ed = session.borrow_mut();
            if ed.selection().is_empty() {
                if let Some(active_id) = active_clip_id_at_playhead(&ed) {
                    let _ = ed.select_clip(active_id);
                }
            }
            let current = build_inspector_state(&ed);
            let aspect = if current.aspect_is_vertical {
                AspectRatio::Vertical9x16
            } else {
                AspectRatio::Landscape16x9
            };
            if let Ok(crop) = CropFrame::new(
                raw_zoom.clamp(1.0, 4.0),
                current.pan_x,
                current.pan_y,
                aspect,
            ) {
                if ed.set_selected_crop(crop).is_ok() {
                    if let Some(win) = weak.upgrade() {
                        sync_editor_ui(&win, &ed, &export_vm.borrow());
                    }
                }
            }
        });
    }

    // Clear clip & overlay selection (clicking empty timeline or viewport background)
    {
        let session = Rc::clone(&session);
        let export_vm = Rc::clone(&export_vm);
        let weak = window.as_weak();
        window.on_clear_selection(move || {
            let mut ed = session.borrow_mut();
            if ed.selection().is_empty() && ed.selected_overlay_id().is_none() {
                return;
            }
            ed.clear_selection();
            if let Some(win) = weak.upgrade() {
                sync_editor_ui(&win, &ed, &export_vm.borrow());
            }
        });
    }

    // Add Overlays above base layer (RF06, RF07)
    {
        let session = Rc::clone(&session);
        let export_vm = Rc::clone(&export_vm);
        let weak = window.as_weak();
        window.on_add_text_overlay(move || {
            let mut ed = session.borrow_mut();
            let start = ed.playhead().as_u64();
            if let Ok(item) = OverlayItem::new(
                start,
                3_000,
                OverlayPosition::centered(),
                OverlayContent::Text {
                    text: "Novo Texto".to_owned(),
                    font_size_px: 48,
                },
            ) {
                let layer_num = ed.overlay_layer_ids().len() + 1;
                let ev = ed.add_overlay_on_new_layer(format!("Texto {layer_num}"), item);
                if let DomainEvent::OverlayAdded { overlay_id, .. } = ev {
                    let _ = ed.select_overlay(overlay_id);
                }
                if let Some(win) = weak.upgrade() {
                    win.set_inspector_open(true);
                    sync_editor_ui(&win, &ed, &export_vm.borrow());
                }
            }
        });
    }

    {
        let session = Rc::clone(&session);
        let export_vm = Rc::clone(&export_vm);
        let weak = window.as_weak();
        let tx = export_tx.clone();
        window.on_add_image_overlay(move || {
            if let Some(sender) = &tx {
                let _ = sender.try_send(ExportCommand::PickImageOverlay);
                return;
            }
            let mut ed = session.borrow_mut();
            let start = ed.playhead().as_u64();
            if let Ok(item) = OverlayItem::new(
                start,
                3_000,
                OverlayPosition::centered(),
                OverlayContent::Image {
                    source_path: PathBuf::from("overlay.png"),
                },
            ) {
                let layer_num = ed.overlay_layer_ids().len() + 1;
                let ev = ed.add_overlay_on_new_layer(format!("Imagem {layer_num}"), item);
                if let DomainEvent::OverlayAdded { overlay_id, .. } = ev {
                    let _ = ed.select_overlay(overlay_id);
                }
                if let Some(win) = weak.upgrade() {
                    win.set_inspector_open(true);
                    sync_editor_ui(&win, &ed, &export_vm.borrow());
                }
            }
        });
    }

    {
        let session = Rc::clone(&session);
        let export_vm = Rc::clone(&export_vm);
        let weak = window.as_weak();
        let tx = export_tx.clone();
        window.on_add_pip_overlay(move || {
            if let Some(sender) = &tx {
                let _ = sender.try_send(ExportCommand::PickPipOverlay);
                return;
            }
            let mut ed = session.borrow_mut();
            let start = ed.playhead().as_u64();
            if let Ok(item) = OverlayItem::new(
                start,
                4_000,
                OverlayPosition::centered(),
                OverlayContent::PipVideo {
                    source_path: PathBuf::from("pip_video.mp4"),
                    in_ms: 0,
                    out_ms: 4_000,
                    muted: true,
                },
            ) {
                let layer_num = ed.overlay_layer_ids().len() + 1;
                let ev = ed.add_overlay_on_new_layer(format!("PiP {layer_num}"), item);
                if let DomainEvent::OverlayAdded { overlay_id, .. } = ev {
                    let _ = ed.select_overlay(overlay_id);
                }
                if let Some(win) = weak.upgrade() {
                    win.set_inspector_open(true);
                    sync_editor_ui(&win, &ed, &export_vm.borrow());
                }
            }
        });
    }

    // Select overlay on timeline or viewport (RF06, RF07)
    {
        let session = Rc::clone(&session);
        let export_vm = Rc::clone(&export_vm);
        let weak = window.as_weak();
        window.on_overlay_clicked(move |idx| {
            if idx < 0 {
                return;
            }
            let mut ed = session.borrow_mut();
            if let Some(id) = ed.overlay_id_at_ui_index(idx as usize) {
                if ed.select_overlay(id).is_ok() {
                    if let Some(win) = weak.upgrade() {
                        win.set_inspector_open(true);
                        sync_editor_ui(&win, &ed, &export_vm.borrow());
                    }
                }
            }
        });
    }

    // Drag overlay horizontally along timeline
    {
        let session = Rc::clone(&session);
        let export_vm = Rc::clone(&export_vm);
        let weak = window.as_weak();
        let tx = export_tx.clone();
        window.on_overlay_moved(move |idx, frac| {
            if idx < 0 {
                return;
            }
            let mut ed = session.borrow_mut();
            let (display_ms, _) = ed.timeline().ruler_scale_ms();
            let target_ms = (display_ms as f64 * f64::from(frac.clamp(0.0, 1.0))).round() as u64;
            if let Some(id) = ed.overlay_id_at_ui_index(idx as usize) {
                let _ = ed.select_overlay(id);
                if ed.move_overlay(id, target_ms).is_ok() {
                    if let Some(win) = weak.upgrade() {
                        sync_editor_ui(&win, &ed, &export_vm.borrow());
                        notify_player_preview(&win, &ed, &tx);
                    }
                }
            }
        });
    }

    // Drag overlay visually inside the Edit Viewport
    {
        let session = Rc::clone(&session);
        let export_vm = Rc::clone(&export_vm);
        let weak = window.as_weak();
        window.on_overlay_repositioned(move |idx, x_norm, y_norm| {
            if idx < 0 {
                return;
            }
            let mut ed = session.borrow_mut();
            if let Some(id) = ed.overlay_id_at_ui_index(idx as usize) {
                let _ = ed.select_overlay(id);
                let current_scale = ed
                    .selected_overlay()
                    .map(|(_, item)| item.position.scale())
                    .unwrap_or(1.0);
                if let Ok(pos) = OverlayPosition::new(
                    x_norm.clamp(0.0, 1.0),
                    y_norm.clamp(0.0, 1.0),
                    current_scale,
                ) {
                    if ed.set_selected_overlay_position(pos).is_ok() {
                        if let Some(win) = weak.upgrade() {
                            sync_editor_ui(&win, &ed, &export_vm.borrow());
                        }
                    }
                }
            }
        });
    }

    // Resize overlay via corner handle in the Edit Viewport
    {
        let session = Rc::clone(&session);
        let export_vm = Rc::clone(&export_vm);
        let weak = window.as_weak();
        window.on_overlay_scaled(move |idx, new_scale| {
            if idx < 0 {
                return;
            }
            let mut ed = session.borrow_mut();
            if let Some(id) = ed.overlay_id_at_ui_index(idx as usize) {
                let _ = ed.select_overlay(id);
                if let Some((_, item)) = ed.selected_overlay() {
                    if let Ok(pos) = OverlayPosition::new(
                        item.position.x_norm(),
                        item.position.y_norm(),
                        new_scale.clamp(0.15, 4.0),
                    ) {
                        if ed.set_selected_overlay_position(pos).is_ok() {
                            if let Some(win) = weak.upgrade() {
                                sync_editor_ui(&win, &ed, &export_vm.borrow());
                            }
                        }
                    }
                }
            }
        });
    }

    // Inline double-click Text overlay editing inside the Edit Viewport
    {
        let session = Rc::clone(&session);
        let export_vm = Rc::clone(&export_vm);
        let weak = window.as_weak();
        window.on_overlay_text_edited(move |idx, text| {
            if idx < 0 {
                return;
            }
            let mut ed = session.borrow_mut();
            if let Some(id) = ed.overlay_id_at_ui_index(idx as usize) {
                let _ = ed.select_overlay(id);
                if ed.set_selected_overlay_text(text.to_string()).is_ok() {
                    if let Some(win) = weak.upgrade() {
                        sync_editor_ui(&win, &ed, &export_vm.borrow());
                    }
                }
            }
        });
    }

    // Trim overlay left/right duration handles on the timeline
    {
        let session = Rc::clone(&session);
        let export_vm = Rc::clone(&export_vm);
        let weak = window.as_weak();
        let tx = export_tx.clone();
        window.on_overlay_trim_start(move |idx, delta_frac| {
            if idx < 0 {
                return;
            }
            let mut ed = session.borrow_mut();
            let (display_ms, _) = ed.timeline().ruler_scale_ms();
            let delta_ms = (display_ms as f64 * f64::from(delta_frac)).round() as i64;
            if let Some(id) = ed.overlay_id_at_ui_index(idx as usize) {
                let _ = ed.select_overlay(id);
                if ed.trim_overlay_start(id, delta_ms).is_ok() {
                    if let Some(win) = weak.upgrade() {
                        sync_editor_ui(&win, &ed, &export_vm.borrow());
                        notify_player_preview(&win, &ed, &tx);
                    }
                }
            }
        });
    }
    {
        let session = Rc::clone(&session);
        let export_vm = Rc::clone(&export_vm);
        let weak = window.as_weak();
        let tx = export_tx.clone();
        window.on_overlay_trim_end(move |idx, delta_frac| {
            if idx < 0 {
                return;
            }
            let mut ed = session.borrow_mut();
            let (display_ms, _) = ed.timeline().ruler_scale_ms();
            let delta_ms = (display_ms as f64 * f64::from(delta_frac)).round() as i64;
            if let Some(id) = ed.overlay_id_at_ui_index(idx as usize) {
                let _ = ed.select_overlay(id);
                if ed.trim_overlay_end(id, delta_ms).is_ok() {
                    if let Some(win) = weak.upgrade() {
                        sync_editor_ui(&win, &ed, &export_vm.borrow());
                        notify_player_preview(&win, &ed, &tx);
                    }
                }
            }
        });
    }

    // Edit selected Text overlay content
    {
        let session = Rc::clone(&session);
        let export_vm = Rc::clone(&export_vm);
        let weak = window.as_weak();
        window.on_overlay_text_changed(move |text| {
            let mut ed = session.borrow_mut();
            if ed.set_selected_overlay_text(text.to_string()).is_ok() {
                if let Some(win) = weak.upgrade() {
                    sync_editor_ui(&win, &ed, &export_vm.borrow());
                }
            }
        });
    }

    // Adjust selected Text overlay font size
    {
        let session = Rc::clone(&session);
        let export_vm = Rc::clone(&export_vm);
        let weak = window.as_weak();
        window.on_adjust_overlay_font_size(move |delta| {
            let mut ed = session.borrow_mut();
            let current = ed
                .selected_overlay()
                .and_then(|(_, item)| match &item.content {
                    OverlayContent::Text { font_size_px, .. } => Some(*font_size_px),
                    _ => None,
                })
                .unwrap_or(48);
            let next = (current as i32 + delta).clamp(12, 160) as u32;
            if ed.set_selected_overlay_font_size(next).is_ok() {
                if let Some(win) = weak.upgrade() {
                    sync_editor_ui(&win, &ed, &export_vm.borrow());
                }
            }
        });
    }

    // Adjust selected overlay duration
    {
        let session = Rc::clone(&session);
        let export_vm = Rc::clone(&export_vm);
        let weak = window.as_weak();
        window.on_adjust_overlay_duration(move |delta_ms| {
            let mut ed = session.borrow_mut();
            let current = ed
                .selected_overlay()
                .map(|(_, item)| item.duration_ms())
                .unwrap_or(3_000);
            let next = (current as i64 + i64::from(delta_ms)).max(500) as u64;
            if ed.set_selected_overlay_duration(next).is_ok() {
                if let Some(win) = weak.upgrade() {
                    sync_editor_ui(&win, &ed, &export_vm.borrow());
                }
            }
        });
    }

    // Adjust selected overlay scale
    {
        let session = Rc::clone(&session);
        let export_vm = Rc::clone(&export_vm);
        let weak = window.as_weak();
        window.on_adjust_overlay_scale(move |step| {
            let mut ed = session.borrow_mut();
            if let Some((_, item)) = ed.selected_overlay() {
                let next_scale = (item.position.scale() + step as f32 * 0.1).clamp(0.1, 4.0);
                if let Ok(pos) =
                    OverlayPosition::new(item.position.x_norm(), item.position.y_norm(), next_scale)
                {
                    if ed.set_selected_overlay_position(pos).is_ok() {
                        if let Some(win) = weak.upgrade() {
                            sync_editor_ui(&win, &ed, &export_vm.borrow());
                        }
                    }
                }
            }
        });
    }

    // Delete selected overlay layer
    {
        let session = Rc::clone(&session);
        let export_vm = Rc::clone(&export_vm);
        let weak = window.as_weak();
        let tx = export_tx.clone();
        window.on_delete_selected_overlay(move || {
            let mut ed = session.borrow_mut();
            if ed.remove_selected_overlay().is_ok() {
                if let Some(win) = weak.upgrade() {
                    sync_editor_ui(&win, &ed, &export_vm.borrow());
                    notify_player_preview(&win, &ed, &tx);
                }
            }
        });
    }

    // Track visibility & lock toggles
    {
        let session = Rc::clone(&session);
        window.on_begin_edit_gesture(move || {
            session.borrow_mut().begin_undo_batch();
        });
    }
    {
        let session = Rc::clone(&session);
        window.on_end_edit_gesture(move || {
            session.borrow_mut().end_undo_batch();
        });
    }
    {
        let session = Rc::clone(&session);
        let export_vm = Rc::clone(&export_vm);
        let weak = window.as_weak();
        window.on_toggle_base_visible(move || {
            let mut ed = session.borrow_mut();
            ed.toggle_base_track_visible();
            if let Some(win) = weak.upgrade() {
                sync_editor_ui(&win, &ed, &export_vm.borrow());
            }
        });
    }
    {
        let session = Rc::clone(&session);
        let export_vm = Rc::clone(&export_vm);
        let weak = window.as_weak();
        window.on_toggle_base_locked(move || {
            let mut ed = session.borrow_mut();
            ed.toggle_base_track_locked();
            if let Some(win) = weak.upgrade() {
                sync_editor_ui(&win, &ed, &export_vm.borrow());
            }
        });
    }
    {
        let session = Rc::clone(&session);
        let export_vm = Rc::clone(&export_vm);
        let weak = window.as_weak();
        window.on_toggle_overlay_visible(move |idx| {
            if idx < 0 {
                return;
            }
            let mut ed = session.borrow_mut();
            ed.toggle_overlay_layer_visible(idx as usize);
            if let Some(win) = weak.upgrade() {
                sync_editor_ui(&win, &ed, &export_vm.borrow());
            }
        });
    }
    {
        let session = Rc::clone(&session);
        let export_vm = Rc::clone(&export_vm);
        let weak = window.as_weak();
        window.on_toggle_overlay_locked(move |idx| {
            if idx < 0 {
                return;
            }
            let mut ed = session.borrow_mut();
            ed.toggle_overlay_layer_locked(idx as usize);
            if let Some(win) = weak.upgrade() {
                sync_editor_ui(&win, &ed, &export_vm.borrow());
            }
        });
    }
    {
        let session = Rc::clone(&session);
        let export_vm = Rc::clone(&export_vm);
        let weak = window.as_weak();
        window.on_toggle_audio_locked(move || {
            let mut ed = session.borrow_mut();
            ed.toggle_audio_track_locked();
            if let Some(win) = weak.upgrade() {
                sync_editor_ui(&win, &ed, &export_vm.borrow());
            }
        });
    }

    // Select audio clip on the dedicated bottom audio track (RF08, RF10)
    {
        let session = Rc::clone(&session);
        let export_vm = Rc::clone(&export_vm);
        let weak = window.as_weak();
        window.on_audio_clip_clicked(move |idx| {
            if idx < 0 {
                return;
            }
            let mut ed = session.borrow_mut();
            if ed.select_audio_clip_at(idx as usize).is_ok() {
                if let Some(win) = weak.upgrade() {
                    sync_editor_ui(&win, &ed, &export_vm.borrow());
                }
            }
        });
    }

    // Drag audio clip horizontally along timeline (RF08)
    {
        let session = Rc::clone(&session);
        let export_vm = Rc::clone(&export_vm);
        let weak = window.as_weak();
        window.on_audio_clip_moved(move |idx, frac| {
            if idx < 0 {
                return;
            }
            let mut ed = session.borrow_mut();
            let (display_ms, _) = ed.timeline().ruler_scale_ms();
            let target_ms = (display_ms as f64 * f64::from(frac.clamp(0.0, 1.0))).round() as u64;
            if ed.move_audio_clip(idx as usize, target_ms).is_ok() {
                if let Some(win) = weak.upgrade() {
                    sync_editor_ui(&win, &ed, &export_vm.borrow());
                }
            }
        });
    }

    // Trim left edge of an audio clip on timeline (RF08)
    {
        let session = Rc::clone(&session);
        let export_vm = Rc::clone(&export_vm);
        let weak = window.as_weak();
        window.on_audio_clip_trim_start(move |idx, delta_frac| {
            if idx < 0 {
                return;
            }
            let mut ed = session.borrow_mut();
            let (display_ms, _) = ed.timeline().ruler_scale_ms();
            let delta_ms = (display_ms as f64 * f64::from(delta_frac)).round() as i64;
            if delta_ms != 0 && ed.trim_audio_clip_start(idx as usize, delta_ms).is_ok() {
                if let Some(win) = weak.upgrade() {
                    sync_editor_ui(&win, &ed, &export_vm.borrow());
                }
            }
        });
    }

    // Trim right edge of an audio clip on timeline (RF08)
    {
        let session = Rc::clone(&session);
        let export_vm = Rc::clone(&export_vm);
        let weak = window.as_weak();
        window.on_audio_clip_trim_end(move |idx, delta_frac| {
            if idx < 0 {
                return;
            }
            let mut ed = session.borrow_mut();
            let (display_ms, _) = ed.timeline().ruler_scale_ms();
            let delta_ms = (display_ms as f64 * f64::from(delta_frac)).round() as i64;
            if delta_ms != 0 && ed.trim_audio_clip_end(idx as usize, delta_ms).is_ok() {
                if let Some(win) = weak.upgrade() {
                    sync_editor_ui(&win, &ed, &export_vm.borrow());
                }
            }
        });
    }

    // Undo / Redo
    {
        let session = Rc::clone(&session);
        let export_vm = Rc::clone(&export_vm);
        let weak = window.as_weak();
        let tx = export_tx.clone();
        window.on_undo_clicked(move || {
            let mut ed = session.borrow_mut();
            if ed.undo().is_ok() {
                if let Some(win) = weak.upgrade() {
                    sync_editor_ui(&win, &ed, &export_vm.borrow());
                    notify_player_preview(&win, &ed, &tx);
                }
            }
        });
    }

    {
        let session = Rc::clone(&session);
        let export_vm = Rc::clone(&export_vm);
        let weak = window.as_weak();
        let tx = export_tx.clone();
        window.on_redo_clicked(move || {
            let mut ed = session.borrow_mut();
            if ed.redo().is_ok() {
                if let Some(win) = weak.upgrade() {
                    sync_editor_ui(&win, &ed, &export_vm.borrow());
                    notify_player_preview(&win, &ed, &tx);
                }
            }
        });
    }

    // Voiceover 3..2..1 countdown & live toggle (RF10, TASK-12)
    {
        let session = Rc::clone(&session);
        let timer = Rc::clone(&countdown_timer);
        let weak = window.as_weak();
        let tx = export_tx.clone();
        window.on_toggle_voiceover(move || {
            let Some(win) = weak.upgrade() else {
                return;
            };
            let phase = win.get_voiceover_phase();
            if phase != 0 {
                timer.stop();
                win.set_voiceover_phase(0);
                win.set_voiceover_elapsed_label(SharedString::from("00:00"));
                win.set_status_kind(0);
                win.set_status_label(SharedString::from("STANDBY"));
                if phase < 0 {
                    if let Some(sender) = &tx {
                        let _ = sender.try_send(ExportCommand::StopVoiceover);
                    }
                }
                return;
            }

            // Start 3..2..1 countdown, then live duration counter
            win.set_voiceover_phase(3);
            win.set_voiceover_elapsed_label(SharedString::from("00:00"));
            let weak_tick = win.as_weak();
            let timer_inner = Rc::clone(&timer);
            let session_inner = Rc::clone(&session);
            let tx_inner = tx.clone();
            let elapsed_secs = Cell::new(0_u32);

            timer.start(TimerMode::Repeated, Duration::from_secs(1), move || {
                let Some(w) = weak_tick.upgrade() else {
                    timer_inner.stop();
                    return;
                };
                let current = w.get_voiceover_phase();
                if current > 1 {
                    w.set_voiceover_phase(current - 1);
                } else if current == 1 {
                    elapsed_secs.set(0);
                    w.set_voiceover_phase(-1);
                    w.set_voiceover_elapsed_label(SharedString::from("00:00"));
                    w.set_status_kind(1);
                    w.set_status_label(SharedString::from("VOZ REC"));
                    if let Some(sender) = &tx_inner {
                        let ed = session_inner.borrow();
                        let _ = sender.try_send(ExportCommand::StartVoiceover {
                            timeline: ed.timeline().clone(),
                            start_ms: ed.playhead().as_u64(),
                        });
                    }
                } else if current < 0 {
                    let next = elapsed_secs.get().saturating_add(1);
                    elapsed_secs.set(next);
                    w.set_voiceover_elapsed_label(SharedString::from(format!(
                        "{:02}:{:02}",
                        next / 60,
                        next % 60
                    )));
                } else {
                    timer_inner.stop();
                }
            });
        });
    }

    // Ensure the Export Modal opens with a quality preset matching the active editing orientation
    {
        let session = Rc::clone(&session);
        let export_vm = Rc::clone(&export_vm);
        let weak = window.as_weak();
        window.on_request_export(move || {
            let Some(win) = weak.upgrade() else {
                return;
            };
            let vertical = win.get_editor_aspect_vertical();
            let mut evm = export_vm.borrow_mut();
            let prefer_30fps = evm.preset_index % 2 == 1;
            if vertical && evm.preset_index < 4 {
                evm.preset_index = if prefer_30fps { 5 } else { 4 };
            } else if !vertical && evm.preset_index >= 4 {
                evm.preset_index = if prefer_30fps { 1 } else { 0 };
            }
            win.set_export_preset_index(evm.preset_index);
            win.set_export_strategy_hint(SharedString::from(
                evm.strategy_hint(session.borrow().timeline()),
            ));
        });
    }

    // Export Modal preset selection & confirm (TASK-12)
    {
        let session = Rc::clone(&session);
        let export_vm = Rc::clone(&export_vm);
        let weak = window.as_weak();
        window.on_select_export_preset(move |idx| {
            let mut evm = export_vm.borrow_mut();
            evm.preset_index = idx;
            if let Some(win) = weak.upgrade() {
                win.set_export_strategy_hint(SharedString::from(
                    evm.strategy_hint(session.borrow().timeline()),
                ));
            }
        });
    }

    {
        let weak = window.as_weak();
        let tx = export_tx.clone();
        window.on_pick_export_path(move || {
            let current = weak
                .upgrade()
                .map(|w| PathBuf::from(w.get_export_output_path().as_str()))
                .unwrap_or_else(|| PathBuf::from("nitiscut_export.mp4"));
            if let Some(sender) = &tx {
                let _ = sender.try_send(ExportCommand::PickExportPath {
                    current_path: current,
                });
            }
        });
    }

    {
        let tx = export_tx.clone();
        window.on_cancel_export(move || {
            if let Some(sender) = &tx {
                let _ = sender.try_send(ExportCommand::CancelExport);
            }
        });
    }

    {
        let weak = window.as_weak();
        let tx = export_tx.clone();
        window.on_open_export_folder(move || {
            let current = weak
                .upgrade()
                .map(|w| PathBuf::from(w.get_export_output_path().as_str()))
                .unwrap_or_else(|| PathBuf::from("nitiscut_export.mp4"));
            if let Some(sender) = &tx {
                let _ = sender.try_send(ExportCommand::OpenExportFolder {
                    output_path: current,
                });
            }
        });
    }

    {
        let session = Rc::clone(&session);
        let export_vm = Rc::clone(&export_vm);
        let weak = window.as_weak();
        let tx = export_tx.clone();
        window.on_confirm_export(move || {
            let evm = export_vm.borrow();
            let timeline_snapshot = session.borrow().timeline().clone();
            let chosen_path = if let Some(win) = weak.upgrade() {
                win.set_is_exporting(true);
                win.set_export_completed(false);
                win.set_export_error(SharedString::new());
                win.set_export_progress(0.0);
                let raw = win.get_export_output_path().to_string();
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    evm.output_path.clone()
                } else {
                    PathBuf::from(trimmed)
                }
            } else {
                evm.output_path.clone()
            };
            if let Some(sender) = &tx {
                let _ = sender.try_send(ExportCommand::StartExport {
                    timeline: timeline_snapshot,
                    preset: evm.active_preset(),
                    output_path: chosen_path,
                });
            }
        });
    }

    {
        let tx = export_tx.clone();
        window.on_import_video_clicked(move || {
            if let Some(sender) = &tx {
                let _ = sender.try_send(ExportCommand::ImportVideo);
            }
        });
    }

    {
        let tx = export_tx.clone();
        window.on_import_audio_clicked(move || {
            if let Some(sender) = &tx {
                let _ = sender.try_send(ExportCommand::ImportAudio);
            }
        });
    }

    {
        let session = Rc::clone(&session);
        let tx = export_tx.clone();
        window.on_toggle_playback(move || {
            if let Some(sender) = &tx {
                let ed = session.borrow();
                let _ = sender.try_send(ExportCommand::TogglePlayback {
                    timeline: ed.timeline().clone(),
                    start_ms: ed.playhead().as_u64(),
                });
            }
        });
    }

    // Projects Hub callbacks (TASK-16)
    {
        let tx = export_tx.clone();
        let weak = window.as_weak();
        window.on_create_project(move |name| {
            let trimmed = name.trim().to_owned();
            if let Some(win) = weak.upgrade() {
                win.set_new_project_name(SharedString::new());
            }
            if let Some(sender) = &tx {
                let _ = sender.try_send(ExportCommand::CreateProject { name: trimmed });
            }
        });
    }

    {
        let tx = export_tx.clone();
        window.on_open_project(move |idx| {
            if let Some(sender) = &tx {
                let _ = sender.try_send(ExportCommand::OpenProject {
                    index: idx.max(0) as usize,
                });
            }
        });
    }

    {
        let tx = export_tx.clone();
        window.on_show_project_in_folder(move |idx| {
            if let Some(sender) = &tx {
                let _ = sender.try_send(ExportCommand::ShowProjectInFolder {
                    index: idx.max(0) as usize,
                });
            }
        });
    }

    {
        let tx = export_tx.clone();
        window.on_rename_project_by_index(move |idx, new_name| {
            let trimmed = new_name.trim().to_owned();
            if trimmed.is_empty() {
                return;
            }
            if let Some(sender) = &tx {
                let _ = sender.try_send(ExportCommand::RenameProjectByIndex {
                    index: idx.max(0) as usize,
                    new_name: trimmed,
                });
            }
        });
    }

    {
        let tx = export_tx.clone();
        window.on_delete_project(move |idx| {
            if let Some(sender) = &tx {
                let _ = sender.try_send(ExportCommand::DeleteProject {
                    index: idx.max(0) as usize,
                });
            }
        });
    }

    {
        let tx = export_tx.clone();
        window.on_open_project_folder(move || {
            if let Some(sender) = &tx {
                let _ = sender.try_send(ExportCommand::OpenProjectFolder);
            }
        });
    }

    {
        let tx = export_tx.clone();
        window.on_open_active_project_folder(move || {
            if let Some(sender) = &tx {
                let _ = sender.try_send(ExportCommand::OpenActiveProjectInExplorer);
            }
        });
    }

    {
        let tx = export_tx.clone();
        window.on_open_projects_root_folder(move || {
            if let Some(sender) = &tx {
                let _ = sender.try_send(ExportCommand::OpenProjectsRootInExplorer);
            }
        });
    }

    {
        let tx = export_tx.clone();
        window.on_change_projects_root_folder(move || {
            if let Some(sender) = &tx {
                let _ = sender.try_send(ExportCommand::ChangeProjectsRoot);
            }
        });
    }

    {
        let tx = export_tx.clone();
        window.on_project_search_changed(move |query| {
            if let Some(sender) = &tx {
                let _ = sender.try_send(ExportCommand::FilterProjects {
                    query: query.to_string(),
                });
            }
        });
    }

    {
        let tx = export_tx.clone();
        window.on_project_sort_changed(move |sort_mode| {
            if let Some(sender) = &tx {
                let _ = sender.try_send(ExportCommand::SetProjectSortMode { sort_mode });
            }
        });
    }

    {
        let tx = export_tx.clone();
        window.on_refresh_projects(move || {
            if let Some(sender) = &tx {
                let _ = sender.try_send(ExportCommand::RefreshProjects);
            }
        });
    }

    {
        let tx = export_tx.clone();
        window.on_rename_project(move |new_name| {
            let trimmed = new_name.trim().to_owned();
            if trimmed.is_empty() {
                return;
            }
            if let Some(sender) = &tx {
                let _ = sender.try_send(ExportCommand::RenameActiveProject { new_name: trimmed });
            }
        });
    }

    {
        let tx = export_tx;
        window.on_open_external_url(move |url| {
            let trimmed = url.trim().to_owned();
            if trimmed.starts_with("https://") {
                if let Some(sender) = &tx {
                    let _ = sender.try_send(ExportCommand::OpenUrl { url: trimmed });
                }
            }
        });
    }
}

/// Wires frameless window chrome controls (native OS drag, restore-on-drag from maximized,
/// minimize, maximize, close) and keeps `is-maximized` in sync with OS window events.
pub fn wire_window_controls(window: &MainWindow) {
    let initial_size = window.window().size();
    let restored_size = Rc::new(Cell::new(
        if initial_size.width > 0 && initial_size.height > 0 {
            initial_size
        } else {
            slint::PhysicalSize::new(1360, 820)
        },
    ));

    // Keep Slint `is-maximized` (and resize-border-width) in sync with OS Snap / shortcuts
    {
        let weak_event = window.as_weak();
        let restored_for_event = Rc::clone(&restored_size);
        window
            .window()
            .on_winit_window_event(move |slint_win, event| {
                if matches!(
                    event,
                    winit::event::WindowEvent::Resized(_) | winit::event::WindowEvent::Moved(_)
                ) {
                    let is_max = slint_win.is_maximized();
                    if !is_max {
                        let size = slint_win.size();
                        if size.width > 0 && size.height > 0 {
                            restored_for_event.set(size);
                        }
                    }
                    if let Some(win) = weak_event.upgrade() {
                        if win.get_is_maximized() != is_max {
                            win.set_is_maximized(is_max);
                        }
                    }
                }
                EventResult::Propagate
            });
    }

    let weak_drag = window.as_weak();
    let restored_for_drag = Rc::clone(&restored_size);
    window.on_start_window_drag(move |mouse_x, mouse_y, titlebar_width| {
        let Some(win) = weak_drag.upgrade() else {
            return;
        };
        let slint_win = win.window();

        if slint_win.is_maximized() {
            let scale = slint_win.scale_factor().max(1.0);
            let max_pos = slint_win.position();
            let max_size = slint_win.size();
            let cursor_phys_x = max_pos.x + (mouse_x * scale).round() as i32;
            let cursor_phys_y = max_pos.y + (mouse_y * scale).round() as i32;
            let ratio_x = if titlebar_width > 1.0 {
                (mouse_x / titlebar_width).clamp(0.08, 0.92)
            } else {
                0.5
            };

            slint_win.set_maximized(false);
            win.set_is_maximized(false);

            let mut target_size = slint_win.size();
            if target_size.width >= max_size.width.saturating_sub(24) {
                let saved = restored_for_drag.get();
                if saved.width > 0 && saved.width < max_size.width.saturating_sub(24) {
                    target_size = saved;
                } else {
                    let w = ((max_size.width as f32) * 0.85).round() as u32;
                    let h = ((max_size.height as f32) * 0.85).round() as u32;
                    target_size = slint::PhysicalSize::new(w.max(800), h.max(540));
                    slint_win.set_size(slint::WindowSize::Physical(target_size));
                }
            }

            let new_x = cursor_phys_x - (target_size.width as f32 * ratio_x).round() as i32;
            let new_y = cursor_phys_y - (mouse_y * scale).round() as i32;
            slint_win.set_position(slint::WindowPosition::Physical(
                slint::PhysicalPosition::new(new_x, new_y),
            ));
        } else {
            let size = slint_win.size();
            if size.width > 0 && size.height > 0 {
                restored_for_drag.set(size);
            }
        }

        let _ = slint_win.with_winit_window(|winit_win| {
            if let Err(err) = winit_win.drag_window() {
                tracing::debug!(error = %err, "native OS window drag failed");
            }
        });
    });

    let weak_resize = window.as_weak();
    window.on_start_window_resize(move |dir_code| {
        let Some(win) = weak_resize.upgrade() else {
            return;
        };
        let slint_win = win.window();
        if slint_win.is_maximized() {
            return;
        }
        let dir = match dir_code {
            0 => winit::window::ResizeDirection::North,
            1 => winit::window::ResizeDirection::South,
            2 => winit::window::ResizeDirection::West,
            3 => winit::window::ResizeDirection::East,
            4 => winit::window::ResizeDirection::NorthWest,
            5 => winit::window::ResizeDirection::NorthEast,
            6 => winit::window::ResizeDirection::SouthWest,
            7 => winit::window::ResizeDirection::SouthEast,
            _ => return,
        };
        let _ = slint_win.with_winit_window(|winit_win| {
            if let Err(err) = winit_win.drag_resize_window(dir) {
                tracing::debug!(error = %err, "native OS window resize failed");
            }
        });
    });

    let weak_close = window.as_weak();
    window.on_request_close(move || {
        if let Some(win) = weak_close.upgrade() {
            if let Err(err) = win.hide() {
                tracing::error!(error = %err, "failed to hide main window on close");
            }
        }
    });

    let weak_min = window.as_weak();
    window.on_request_minimize(move || {
        if let Some(win) = weak_min.upgrade() {
            win.window().set_minimized(true);
        }
    });

    let weak_max = window.as_weak();
    let restored_for_max = Rc::clone(&restored_size);
    window.on_request_toggle_maximize(move || {
        if let Some(win) = weak_max.upgrade() {
            let slint_win = win.window();
            let next = !slint_win.is_maximized();
            if next {
                let size = slint_win.size();
                if size.width > 0 && size.height > 0 {
                    restored_for_max.set(size);
                }
            }
            slint_win.set_maximized(next);
            win.set_is_maximized(next);
        }
    });
}

/// Standalone UI runner (used before Composition Root wiring in TASK-13).
pub fn run_app() -> Result<(), UiError> {
    let window = MainWindow::new()?;
    wire_window_controls(&window);
    wire_record_controls(&window, None);

    let session = Rc::new(RefCell::new(EditorSession::default()));
    wire_editor_and_export_controls(&window, session, None);

    window.on_mode_changed(|mode| {
        let mode_name = if mode == 0 { "Gravar" } else { "Editar" };
        tracing::debug!(mode = mode_name, "switched UI workspace mode");
    });

    window.run()?;
    Ok(())
}

/// Parses a user-typed timecode string into milliseconds (`HH:MM:SS:FF`, `HH:MM:SS`, `MM:SS`, or seconds).
#[must_use]
pub fn parse_timecode_input(raw: &str, fps: u32) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let normalized = trimmed.replace(',', ".");
    let parts: Vec<&str> = normalized.split(':').collect();
    let fps_u64 = u64::from(fps.max(1));

    match parts.as_slice() {
        [secs_str] => {
            let secs: f64 = secs_str.trim().parse().ok()?;
            if !secs.is_finite() || secs < 0.0 {
                return None;
            }
            Some((secs * 1000.0).round() as u64)
        }
        [mins_str, secs_str] => {
            let mins: u64 = mins_str.trim().parse().ok()?;
            let secs: f64 = secs_str.trim().parse().ok()?;
            if !secs.is_finite() || secs < 0.0 {
                return None;
            }
            Some(
                mins.saturating_mul(60_000)
                    .saturating_add((secs * 1000.0).round() as u64),
            )
        }
        [hours_str, mins_str, secs_str] => {
            let hours: u64 = hours_str.trim().parse().ok()?;
            let mins: u64 = mins_str.trim().parse().ok()?;
            let secs: f64 = secs_str.trim().parse().ok()?;
            if !secs.is_finite() || secs < 0.0 {
                return None;
            }
            Some(
                hours
                    .saturating_mul(3_600_000)
                    .saturating_add(mins.saturating_mul(60_000))
                    .saturating_add((secs * 1000.0).round() as u64),
            )
        }
        [hours_str, mins_str, secs_str, frames_str] => {
            let hours: u64 = hours_str.trim().parse().ok()?;
            let mins: u64 = mins_str.trim().parse().ok()?;
            let secs: u64 = secs_str.trim().parse().ok()?;
            let frames: u64 = frames_str.trim().parse().ok()?;
            let frame_ms = frames.saturating_mul(1_000) / fps_u64;
            Some(
                hours
                    .saturating_mul(3_600_000)
                    .saturating_add(mins.saturating_mul(60_000))
                    .saturating_add(secs.saturating_mul(1_000))
                    .saturating_add(frame_ms),
            )
        }
        _ => None,
    }
}

#[cfg(test)]
mod timecode_tests {
    use super::parse_timecode_input;

    #[test]
    fn parses_smpte_hms_ms_and_seconds() {
        assert_eq!(parse_timecode_input("00:01:23:15", 30), Some(83_500));
        assert_eq!(parse_timecode_input("01:02:03", 30), Some(3_723_000));
        assert_eq!(parse_timecode_input("02:30", 30), Some(150_000));
        assert_eq!(parse_timecode_input("12.5", 30), Some(12_500));
        assert_eq!(parse_timecode_input("12,5", 30), Some(12_500));
        assert_eq!(parse_timecode_input("invalid", 30), None);
    }
}
