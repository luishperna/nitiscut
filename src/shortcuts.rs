//! In-memory customizable keyboard shortcuts registry & Slint synchronization.
//!
//! Loaded once at startup from `settings.json` and kept in RAM inside Slint's
//! `ShortcutState` global for O(1) key matching and dynamic tooltip updates
//! without any disk I/O during editing.

use nitiscut_ui::{MainWindow, ShortcutBinding, ShortcutState};
use slint::{ComponentHandle, SharedString};
use std::collections::BTreeMap;

/// Serialized representation of a single keybinding in `settings.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedShortcut {
    pub key: String,
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
}

impl SavedShortcut {
    #[must_use]
    pub fn new(key: &str, ctrl: bool, shift: bool, alt: bool) -> Self {
        Self {
            key: key.to_owned(),
            ctrl,
            shift,
            alt,
        }
    }

    #[must_use]
    pub fn empty() -> Self {
        Self {
            key: String::new(),
            ctrl: false,
            shift: false,
            alt: false,
        }
    }

    #[must_use]
    pub fn format_label(&self) -> String {
        if self.key.is_empty() {
            return String::new();
        }
        let mut parts: Vec<String> = Vec::with_capacity(4);
        if self.ctrl {
            parts.push("Ctrl".to_owned());
        }
        if self.shift {
            parts.push("Shift".to_owned());
        }
        if self.alt {
            parts.push("Alt".to_owned());
        }
        let key_disp = match self.key.as_str() {
            "space" => "Espaço".to_owned(),
            "left" => "←".to_owned(),
            "right" => "→".to_owned(),
            "up" => "↑".to_owned(),
            "down" => "↓".to_owned(),
            "delete" => "Del".to_owned(),
            "backspace" => "Backspace".to_owned(),
            "enter" => "Enter".to_owned(),
            "tab" => "Tab".to_owned(),
            "home" => "Home".to_owned(),
            "end" => "End".to_owned(),
            "pageup" => "PgUp".to_owned(),
            "pagedown" => "PgDn".to_owned(),
            "=" => "+".to_owned(),
            other => other.to_uppercase(),
        };
        parts.push(key_disp);
        parts.join("+")
    }

    #[must_use]
    pub fn to_slint(&self) -> ShortcutBinding {
        ShortcutBinding {
            key: SharedString::from(self.key.as_str()),
            ctrl: self.ctrl,
            shift: self.shift,
            alt: self.alt,
            label: SharedString::from(self.format_label()),
        }
    }

    #[must_use]
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "key": self.key,
            "ctrl": self.ctrl,
            "shift": self.shift,
            "alt": self.alt,
        })
    }

    #[must_use]
    pub fn from_json(val: &serde_json::Value) -> Option<Self> {
        let obj = val.as_object()?;
        let key = obj.get("key")?.as_str()?.to_owned();
        let ctrl = obj
            .get("ctrl")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let shift = obj
            .get("shift")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let alt = obj
            .get("alt")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        Some(Self {
            key,
            ctrl,
            shift,
            alt,
        })
    }
}

fn action_display_name(action_id: &str) -> &'static str {
    match action_id {
        "play_pause" => "Reproduzir / Pausar",
        "step_back" => "Voltar 1 quadro",
        "step_forward" => "Avançar 1 quadro",
        "prev_take" => "Take anterior",
        "next_take" => "Próximo take",
        "toggle_fullscreen" => "Expandir prévia",
        "zoom_in" => "Aumentar zoom da timeline",
        "zoom_out" => "Reduzir zoom da timeline",
        "zoom_fit" => "Ajustar timeline à tela",
        "split" => "Dividir clipe na agulha",
        "merge" => "Juntar clipes selecionados",
        "duplicate" => "Copiar e colar (duplicar)",
        "delete" => "Excluir selecionado",
        "mute" => "Mutar / Desmutar clipe",
        "add_text" => "Adicionar Texto",
        "add_image" => "Adicionar Imagem",
        "add_pip" => "Adicionar Vídeo PiP",
        "voiceover" => "Gravar / Parar narração",
        "save" => "Salvar projeto",
        "select_all" => "Selecionar todos os clipes",
        "import_video" => "Importar vídeos",
        "export" => "Exportar vídeo completo",
        "undo" => "Desfazer",
        "redo" => "Refazer",
        _ => "outro comando",
    }
}

/// Complete in-memory table of all editable NitisCut shortcuts.
#[derive(Debug, Clone)]
pub struct ShortcutRegistry {
    bindings: BTreeMap<String, SavedShortcut>,
}

impl ShortcutRegistry {
    /// Returns the factory-default shortcut map.
    #[must_use]
    pub fn defaults() -> Self {
        let mut m = BTreeMap::new();
        // Reprodução e Navegação
        m.insert(
            "play_pause".to_owned(),
            SavedShortcut::new("space", false, false, false),
        );
        m.insert(
            "step_back".to_owned(),
            SavedShortcut::new("left", false, false, false),
        );
        m.insert(
            "step_forward".to_owned(),
            SavedShortcut::new("right", false, false, false),
        );
        m.insert(
            "prev_take".to_owned(),
            SavedShortcut::new("left", true, false, false),
        );
        m.insert(
            "next_take".to_owned(),
            SavedShortcut::new("right", true, false, false),
        );
        m.insert(
            "toggle_fullscreen".to_owned(),
            SavedShortcut::new("f", false, false, false),
        );
        m.insert(
            "zoom_in".to_owned(),
            SavedShortcut::new("=", true, false, false),
        );
        m.insert(
            "zoom_out".to_owned(),
            SavedShortcut::new("-", true, false, false),
        );
        m.insert(
            "zoom_fit".to_owned(),
            SavedShortcut::new("0", true, false, false),
        );

        // Edição e Camadas
        m.insert(
            "split".to_owned(),
            SavedShortcut::new("s", false, false, false),
        );
        m.insert(
            "merge".to_owned(),
            SavedShortcut::new("j", false, false, false),
        );
        m.insert(
            "duplicate".to_owned(),
            SavedShortcut::new("d", true, false, false),
        );
        m.insert(
            "delete".to_owned(),
            SavedShortcut::new("delete", false, false, false),
        );
        m.insert(
            "mute".to_owned(),
            SavedShortcut::new("m", false, false, false),
        );
        m.insert(
            "add_text".to_owned(),
            SavedShortcut::new("t", false, false, false),
        );
        m.insert(
            "add_image".to_owned(),
            SavedShortcut::new("i", false, false, false),
        );
        m.insert(
            "add_pip".to_owned(),
            SavedShortcut::new("p", false, false, false),
        );
        m.insert(
            "voiceover".to_owned(),
            SavedShortcut::new("v", false, false, false),
        );

        // Projeto e Seleção
        m.insert(
            "save".to_owned(),
            SavedShortcut::new("s", true, false, false),
        );
        m.insert(
            "select_all".to_owned(),
            SavedShortcut::new("a", true, false, false),
        );
        m.insert(
            "import_video".to_owned(),
            SavedShortcut::new("i", true, false, false),
        );
        m.insert(
            "export".to_owned(),
            SavedShortcut::new("e", true, false, false),
        );
        m.insert(
            "undo".to_owned(),
            SavedShortcut::new("z", true, false, false),
        );
        m.insert(
            "redo".to_owned(),
            SavedShortcut::new("y", true, false, false),
        );

        Self { bindings: m }
    }

    /// Merges persisted overrides from `settings.json` over the factory defaults.
    #[must_use]
    pub fn from_saved(saved: &BTreeMap<String, SavedShortcut>) -> Self {
        let mut reg = Self::defaults();
        for (action_id, binding) in saved {
            if reg.bindings.contains_key(action_id) {
                reg.bindings.insert(action_id.clone(), binding.clone());
            }
        }
        reg
    }

    /// Returns the raw map suitable for serialization into `settings.json`.
    #[must_use]
    pub fn as_map(&self) -> &BTreeMap<String, SavedShortcut> {
        &self.bindings
    }

    /// Checks whether `binding` is already assigned to another action without modifying state.
    #[must_use]
    pub fn find_conflict(&self, action_id: &str, binding: &SavedShortcut) -> Option<&'static str> {
        if !self.bindings.contains_key(action_id) || binding.key.is_empty() {
            return None;
        }
        for (other_id, other_binding) in &self.bindings {
            if other_id != action_id && *other_binding == *binding {
                return Some(action_display_name(other_id));
            }
        }
        None
    }

    /// Rebinds `action_id` to `binding`, clearing any exact duplicate on another action.
    pub fn rebind_force(&mut self, action_id: &str, binding: SavedShortcut) -> bool {
        if !self.bindings.contains_key(action_id) || binding.key.is_empty() {
            return false;
        }
        for (other_id, other_binding) in &mut self.bindings {
            if other_id != action_id && *other_binding == binding {
                *other_binding = SavedShortcut::empty();
            }
        }
        self.bindings.insert(action_id.to_owned(), binding);
        true
    }

    /// Resets all shortcuts to factory defaults.
    pub fn reset_defaults(&mut self) {
        *self = Self::defaults();
    }

    fn binding(&self, id: &str) -> ShortcutBinding {
        self.bindings.get(id).map_or_else(
            || SavedShortcut::empty().to_slint(),
            SavedShortcut::to_slint,
        )
    }

    /// Pushes all shortcuts into Slint's global `ShortcutState` in memory.
    pub fn apply_to_window(&self, window: &MainWindow) {
        let s = window.global::<ShortcutState>();
        s.set_play_pause(self.binding("play_pause"));
        s.set_step_back(self.binding("step_back"));
        s.set_step_forward(self.binding("step_forward"));
        s.set_prev_take(self.binding("prev_take"));
        s.set_next_take(self.binding("next_take"));
        s.set_toggle_fullscreen(self.binding("toggle_fullscreen"));
        s.set_zoom_in(self.binding("zoom_in"));
        s.set_zoom_out(self.binding("zoom_out"));
        s.set_zoom_fit(self.binding("zoom_fit"));

        s.set_split(self.binding("split"));
        s.set_merge(self.binding("merge"));
        s.set_duplicate(self.binding("duplicate"));
        s.set_delete_item(self.binding("delete"));
        s.set_mute(self.binding("mute"));
        s.set_add_text(self.binding("add_text"));
        s.set_add_image(self.binding("add_image"));
        s.set_add_pip(self.binding("add_pip"));
        s.set_voiceover(self.binding("voiceover"));

        s.set_save(self.binding("save"));
        s.set_select_all(self.binding("select_all"));
        s.set_import_video(self.binding("import_video"));
        s.set_export_video(self.binding("export"));
        s.set_undo(self.binding("undo"));
        s.set_redo(self.binding("redo"));
    }
}
