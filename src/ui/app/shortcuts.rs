use super::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Binding {
    key: String,
    ctrl: bool,
    alt: bool,
    shift: bool,
}

impl Binding {
    fn new(key: &str, ctrl: bool, alt: bool, shift: bool) -> Self {
        Self {
            key: key.to_lowercase(),
            ctrl,
            alt,
            shift,
        }
    }
    pub fn from_key(key: &Keystroke) -> Option<Self> {
        if key.modifiers.platform
            || key.modifiers.function
            || matches!(
                key.key.as_str(),
                "escape" | "tab" | "shift" | "control" | "alt" | "meta" | "capslock"
            )
        {
            return None;
        }
        if key.key.is_empty() || (key.modifiers.alt && key.key.eq_ignore_ascii_case("f4")) {
            return None;
        }
        Some(Self::new(
            &key.key,
            key.modifiers.control,
            key.modifiers.alt,
            key.modifiers.shift,
        ))
    }
    pub fn display(&self) -> String {
        let mut parts = Vec::new();
        if self.ctrl {
            parts.push("Ctrl".to_owned());
        }
        if self.alt {
            parts.push("Alt".to_owned());
        }
        if self.shift {
            parts.push("Shift".to_owned());
        }
        parts.push(match self.key.as_str() {
            "space" => "空格".into(),
            "left" => "←".into(),
            "right" => "→".into(),
            "up" => "↑".into(),
            "down" => "↓".into(),
            other => other.to_uppercase(),
        });
        parts.join(" + ")
    }
}

// Stable identifiers also serve as keys in the user's configuration file.
pub(super) const ACTIONS: &[(&str, &str, &str)] = &[
    ("open", "打开文件夹", "文件"),
    ("save", "保存项目", "文件"),
    ("previous", "上一帧", "浏览"),
    ("next", "下一帧", "浏览"),
    ("first", "第一帧", "浏览"),
    ("last", "最后一帧", "浏览"),
    ("play", "播放 / 暂停", "浏览"),
    ("original", "原图 / 调色对比", "浏览"),
    ("keyframe", "标记 / 取消关键帧", "关键帧"),
    ("prev_key", "上一关键帧", "关键帧"),
    ("next_key", "下一关键帧", "关键帧"),
    ("copy", "复制调整", "调整"),
    ("paste", "粘贴调整", "调整"),
    ("reset", "重置当前帧", "调整"),
    ("transition", "自动过渡", "工具"),
    ("deflicker", "分析并去闪烁", "工具"),
    ("render", "渲染视频", "输出"),
    ("adjust_tab", "打开调整面板", "面板"),
    ("tools_tab", "打开工具面板", "面板"),
    ("render_tab", "打开渲染面板", "面板"),
    ("overview", "快捷键总览", "面板"),
];

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Shortcuts {
    bindings: BTreeMap<String, Binding>,
}

impl Default for Shortcuts {
    fn default() -> Self {
        let mut bindings = BTreeMap::new();
        for (id, key, ctrl, shift) in [
            ("open", "o", true, false),
            ("save", "s", true, false),
            ("previous", "left", false, false),
            ("next", "right", false, false),
            ("first", "home", false, false),
            ("last", "end", false, false),
            ("play", "space", false, false),
            ("original", "\\", false, false),
            ("keyframe", "k", false, false),
            ("prev_key", "left", true, false),
            ("next_key", "right", true, false),
            ("copy", "c", true, true),
            ("paste", "v", true, true),
            ("reset", "r", true, true),
            ("transition", "t", true, true),
            ("deflicker", "f", true, true),
            ("render", "e", true, true),
            ("adjust_tab", "1", false, false),
            ("tools_tab", "2", false, false),
            ("render_tab", "3", false, false),
            ("overview", "/", true, false),
        ] {
            bindings.insert(id.into(), Binding::new(key, ctrl, false, shift));
        }
        Self { bindings }
    }
}
impl Shortcuts {
    fn path() -> PathBuf {
        std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."))
            .join("TimelapseAssistant/shortcuts.json")
    }
    pub fn load() -> anyhow::Result<Self> {
        Self::load_from(&Self::path())
    }
    fn load_from(path: &std::path::Path) -> anyhow::Result<Self> {
        if !path.try_exists()? {
            return Ok(Self::default());
        }
        let saved: Self = serde_json::from_slice(&std::fs::read(path)?)?;
        let mut out = Self::default();
        // Overlay known keys on defaults and reject conflicts or malformed bindings.
        for (id, binding) in saved.bindings {
            if !ACTIONS.iter().any(|(name, _, _)| *name == id) {
                continue;
            }
            if binding.key.is_empty()
                || binding.key != binding.key.to_lowercase()
                || matches!(
                    binding.key.as_str(),
                    "escape" | "tab" | "shift" | "control" | "alt" | "meta" | "capslock"
                )
                || (binding.alt && binding.key == "f4")
            {
                anyhow::bail!("无效的快捷键配置");
            }
            out.bindings.insert(id, binding);
        }
        for (id, binding) in &out.bindings {
            if out
                .bindings
                .iter()
                .any(|(other, value)| id != other && binding == value)
            {
                anyhow::bail!("快捷键配置存在冲突");
            }
        }
        Ok(out)
    }
    pub fn save(&self) -> anyhow::Result<()> {
        self.save_to(&Self::path())
    }
    fn save_to(&self, path: &std::path::Path) -> anyhow::Result<()> {
        std::fs::create_dir_all(path.parent().unwrap())?;
        let temp = path.with_extension("tmp");
        std::fs::write(&temp, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(temp, path)?;
        Ok(())
    }
    pub fn get(&self, id: &str) -> Option<&Binding> {
        self.bindings.get(id)
    }
    pub fn action(&self, event: &Keystroke) -> Option<&str> {
        let binding = Binding::from_key(event)?;
        self.bindings
            .iter()
            .find(|(_, b)| **b == binding)
            .map(|(id, _)| id.as_str())
    }
    pub fn set(&mut self, id: &str, binding: Binding) -> Result<(), String> {
        if let Some((other, _)) = self
            .bindings
            .iter()
            .find(|(other, value)| other.as_str() != id && **value == binding)
        {
            let name = ACTIONS
                .iter()
                .find(|(key, _, _)| key == other)
                .map(|(_, name, _)| *name)
                .unwrap_or(other);
            return Err(format!("该快捷键已用于“{name}”，请使用其他组合"));
        }
        self.bindings.insert(id.to_owned(), binding);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{Binding, Shortcuts, ACTIONS};
    use gpui::{Keystroke, Modifiers};

    #[test]
    fn default_bindings_are_unique_and_cover_all_actions() {
        let shortcuts = Shortcuts::default();
        assert_eq!(shortcuts.bindings.len(), ACTIONS.len());
        for (id, _, _) in ACTIONS {
            let binding = shortcuts.get(id).unwrap();
            assert_eq!(
                shortcuts
                    .bindings
                    .values()
                    .filter(|other| *other == binding)
                    .count(),
                1
            );
        }
    }

    #[test]
    fn detects_conflict_and_preserves_previous_binding() {
        let mut shortcuts = Shortcuts::default();
        let before = shortcuts.get("save").unwrap().clone();
        let used = shortcuts.get("open").unwrap().clone();
        assert!(shortcuts.set("save", used).is_err());
        assert_eq!(shortcuts.get("save"), Some(&before));
    }

    #[test]
    fn custom_bindings_round_trip_and_match_keystrokes() {
        let mut shortcuts = Shortcuts::default();
        let custom = Binding::new("f8", true, false, false);
        shortcuts.set("save", custom).unwrap();
        let json = serde_json::to_string(&shortcuts).unwrap();
        let restored: Shortcuts = serde_json::from_str(&json).unwrap();
        let event = Keystroke {
            key: "f8".into(),
            modifiers: Modifiers {
                control: true,
                ..Default::default()
            },
            key_char: None,
        };
        assert_eq!(restored.action(&event), Some("save"));
    }

    #[test]
    fn file_save_reload_and_overwrite() {
        let root =
            std::env::temp_dir().join(format!("timelapse-shortcuts-test-{}", std::process::id()));
        let path = root.join("shortcuts.json");
        let mut shortcuts = Shortcuts::default();
        shortcuts
            .set("save", Binding::new("f8", true, false, false))
            .unwrap();
        shortcuts.save_to(&path).unwrap();
        assert_eq!(
            Shortcuts::load_from(&path).unwrap().get("save"),
            shortcuts.get("save")
        );
        shortcuts
            .set("save", Binding::new("f9", true, false, false))
            .unwrap();
        shortcuts.save_to(&path).unwrap();
        assert_eq!(
            Shortcuts::load_from(&path).unwrap().get("save"),
            shortcuts.get("save")
        );
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn capture_rejects_reserved_keys() {
        let event = Keystroke {
            key: "escape".into(),
            ..Default::default()
        };
        assert_eq!(Binding::from_key(&event), None);
        let event = Keystroke {
            key: "f4".into(),
            modifiers: Modifiers {
                alt: true,
                ..Default::default()
            },
            key_char: None,
        };
        assert_eq!(Binding::from_key(&event), None);
    }
}
