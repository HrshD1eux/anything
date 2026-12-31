use std::path::PathBuf;

use anything_core::SizeDisplayUnit;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeKind {
    Light,
    Dark,
    Classic,
}

impl ThemeKind {
    pub fn label(self) -> &'static str {
        match self {
            ThemeKind::Light => "Light",
            ThemeKind::Dark => "Dark",
            ThemeKind::Classic => "Classic",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "dark" => ThemeKind::Dark,
            "classic" => ThemeKind::Classic,
            _ => ThemeKind::Light,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyChoice {
    AltSpace,
    CtrlSpace,
    CtrlShiftSpace,
    CtrlAltA,
    F12,
}

impl HotkeyChoice {
    pub const ALL: [HotkeyChoice; 5] = [
        HotkeyChoice::AltSpace,
        HotkeyChoice::CtrlSpace,
        HotkeyChoice::CtrlShiftSpace,
        HotkeyChoice::CtrlAltA,
        HotkeyChoice::F12,
    ];

    pub fn label(self) -> &'static str {
        match self {
            HotkeyChoice::AltSpace => "Alt+Space",
            HotkeyChoice::CtrlSpace => "Ctrl+Space",
            HotkeyChoice::CtrlShiftSpace => "Ctrl+Shift+Space",
            HotkeyChoice::CtrlAltA => "Ctrl+Alt+A",
            HotkeyChoice::F12 => "F12",
        }
    }

    pub fn id_str(self) -> &'static str {
        match self {
            HotkeyChoice::AltSpace => "alt+space",
            HotkeyChoice::CtrlSpace => "ctrl+space",
            HotkeyChoice::CtrlShiftSpace => "ctrl+shift+space",
            HotkeyChoice::CtrlAltA => "ctrl+alt+a",
            HotkeyChoice::F12 => "f12",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "ctrl+space" => HotkeyChoice::CtrlSpace,
            "ctrl+shift+space" => HotkeyChoice::CtrlShiftSpace,
            "ctrl+alt+a" => HotkeyChoice::CtrlAltA,
            "f12" => HotkeyChoice::F12,
            _ => HotkeyChoice::AltSpace,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bookmark {
    pub name: String,
    pub query: String,
    pub fuzzy: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomFilter {
    pub name: String,
    pub query: String,
}

pub fn default_custom_filters() -> Vec<CustomFilter> {
    vec![
        CustomFilter {
            name: "Excel".into(),
            query: "ext:xls;xlsx;xlsm;xlsb;csv".into(),
        },
        CustomFilter {
            name: "Word".into(),
            query: "ext:doc;docx;rtf;odt".into(),
        },
        CustomFilter {
            name: "PDF".into(),
            query: "ext:pdf".into(),
        },
        CustomFilter {
            name: "Corel".into(),
            query: "ext:cdr;cmx".into(),
        },
    ]
}

#[derive(Debug, Clone)]
pub struct AppConfig {
    pub theme: ThemeKind,
    pub language: String,
    pub hotkey: HotkeyChoice,
    pub always_on_top: bool,
    pub stop_service_on_close: bool,
    pub excludes_enabled: bool,
    pub show_ext_col: bool,
    pub show_attr_col: bool,
    pub show_pathlen_col: bool,
    pub show_size_col: bool,
    pub show_mod_col: bool,
    pub size_unit: SizeDisplayUnit,
    pub excludes: Vec<String>,
    pub custom_filters: Vec<CustomFilter>,
    pub bookmarks: Vec<Bookmark>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            theme: ThemeKind::Light,
            language: "en".to_string(),
            hotkey: HotkeyChoice::AltSpace,
            always_on_top: false,
            stop_service_on_close: true,
            excludes_enabled: true,
            show_ext_col: false,
            show_attr_col: false,
            show_pathlen_col: false,
            show_size_col: true,
            show_mod_col: true,
            size_unit: SizeDisplayUnit::AutoBytes,
            excludes: default_excludes(),
            custom_filters: default_custom_filters(),
            bookmarks: vec![
                Bookmark {
                    name: "Large (>100MB)".into(),
                    query: "size:>100mb".into(),
                    fuzzy: false,
                },
                Bookmark {
                    name: "Modified Today".into(),
                    query: "dm:today".into(),
                    fuzzy: false,
                },
            ],
        }
    }
}

pub fn default_excludes() -> Vec<String> {
    vec![
        ".git".into(),
        ".cargo".into(),
        "node_modules".into(),
        "target".into(),
        "__pycache__".into(),
        "$Recycle.Bin".into(),
        "System Volume Information".into(),
        "!*".into(),
        "~$*".into(),
        "*.tmp".into(),
        "*~1*".into(),
    ]
}

impl AppConfig {
    pub fn is_portable() -> bool {
        if let Ok(exe) = std::env::current_exe() {
            if let Some(exe_dir) = exe.parent() {
                if exe_dir.join("anything.portable").exists() || exe_dir.join("config.ini").exists()
                {
                    return true;
                }
            }
        }
        false
    }

    pub fn config_path() -> PathBuf {
        if let Ok(exe) = std::env::current_exe() {
            if let Some(exe_dir) = exe.parent() {
                if exe_dir.join("anything.portable").exists() || exe_dir.join("config.ini").exists()
                {
                    return exe_dir.join("config.ini");
                }
            }
        }
        #[cfg(windows)]
        let dir = std::env::var("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("."))
            .join("Anything");
        #[cfg(target_os = "macos")]
        let dir = std::env::var("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("."))
            .join("Library")
            .join("Application Support")
            .join("Anything");
        #[cfg(all(unix, not(target_os = "macos")))]
        let dir = std::env::var("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|_| std::env::var("HOME").map(|h| PathBuf::from(h).join(".config")))
            .unwrap_or_else(|_| PathBuf::from("."))
            .join("anything");
        dir.join("config.ini")
    }

    pub fn load() -> Self {
        let path = Self::config_path();
        let Ok(raw) = std::fs::read_to_string(path) else {
            return Self::default();
        };

        let mut cfg = Self {
            theme: ThemeKind::Light,
            language: "en".to_string(),
            hotkey: HotkeyChoice::AltSpace,
            always_on_top: false,
            stop_service_on_close: true,
            excludes_enabled: true,
            show_ext_col: false,
            show_attr_col: false,
            show_pathlen_col: false,
            show_size_col: true,
            show_mod_col: true,
            size_unit: SizeDisplayUnit::AutoBytes,
            excludes: Vec::new(),
            custom_filters: Vec::new(),
            bookmarks: Vec::new(),
        };
        let mut saw_excludes = false;
        let mut saw_custom_filters = false;
        let mut saw_bookmarks = false;

        for line in raw.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            match k.trim() {
                "theme" => cfg.theme = ThemeKind::from_str_lossy(v),
                "language" => {
                    let lang = v.trim();
                    if !lang.is_empty() {
                        cfg.language = lang.to_string();
                    }
                }
                "hotkey" => cfg.hotkey = HotkeyChoice::from_str_lossy(v),
                "always_on_top" => cfg.always_on_top = v.trim() == "true",
                "stop_service_on_close" => cfg.stop_service_on_close = v.trim() != "false",
                "excludes_enabled" => cfg.excludes_enabled = v.trim() != "false",
                "show_ext_col" => cfg.show_ext_col = v.trim() == "true",
                "show_attr_col" => cfg.show_attr_col = v.trim() == "true",
                "show_pathlen_col" => cfg.show_pathlen_col = v.trim() == "true",
                "show_size_col" => cfg.show_size_col = v.trim() != "false",
                "show_mod_col" => cfg.show_mod_col = v.trim() != "false",
                "size_unit" => cfg.size_unit = SizeDisplayUnit::from_str_lossy(v),
                "exclude" => {
                    saw_excludes = true;
                    let val = v.trim();
                    if !val.is_empty() {
                        cfg.excludes.push(val.to_string());
                    }
                }
                "custom_filter" => {
                    saw_custom_filters = true;
                    if let Some((name, query)) = v.split_once('|') {
                        let n = name.trim();
                        let q = query.trim();
                        if !n.is_empty() && !q.is_empty() {
                            cfg.custom_filters.push(CustomFilter {
                                name: n.to_string(),
                                query: q.to_string(),
                            });
                        }
                    }
                }
                "bookmark" => {
                    saw_bookmarks = true;
                    let parts: Vec<&str> = v.splitn(3, '|').collect();
                    if parts.len() == 3 {
                        cfg.bookmarks.push(Bookmark {
                            name: parts[0].trim().to_string(),
                            fuzzy: parts[1].trim() == "true",
                            query: parts[2].trim().to_string(),
                        });
                    }
                }
                _ => {}
            }
        }

        if !saw_excludes {
            cfg.excludes = default_excludes();
        }
        if !saw_custom_filters {
            cfg.custom_filters = default_custom_filters();
        }
        if !saw_bookmarks {
            cfg.bookmarks = Self::default().bookmarks;
        }
        cfg
    }

    pub fn save(&self) {
        let path = Self::config_path();
        if let Some(p) = path.parent() {
            let _ = std::fs::create_dir_all(p);
        }
        let mut out = String::new();
        out.push_str(&format!("theme={}\n", self.theme.label().to_ascii_lowercase()));
        out.push_str(&format!("language={}\n", self.language));
        out.push_str(&format!("hotkey={}\n", self.hotkey.id_str()));
        out.push_str(&format!("always_on_top={}\n", self.always_on_top));
        out.push_str(&format!("stop_service_on_close={}\n", self.stop_service_on_close));
        out.push_str(&format!("excludes_enabled={}\n", self.excludes_enabled));
        out.push_str(&format!("show_ext_col={}\n", self.show_ext_col));
        out.push_str(&format!("show_attr_col={}\n", self.show_attr_col));
        out.push_str(&format!("show_pathlen_col={}\n", self.show_pathlen_col));
        out.push_str(&format!("show_size_col={}\n", self.show_size_col));
        out.push_str(&format!("show_mod_col={}\n", self.show_mod_col));
        out.push_str(&format!("size_unit={}\n", self.size_unit.id_str()));
        for e in &self.excludes {
            out.push_str(&format!("exclude={}\n", e.replace('\n', "")));
        }
        for f in &self.custom_filters {
            out.push_str(&format!(
                "custom_filter={}|{}\n",
                f.name.replace('|', "/"),
                f.query.replace('\n', " ")
            ));
        }
        for b in &self.bookmarks {
            out.push_str(&format!(
                "bookmark={}|{}|{}\n",
                b.name.replace('|', "/"),
                b.fuzzy,
                b.query.replace('\n', " ")
            ));
        }
        let _ = std::fs::write(path, out);
    }

    pub fn active_excludes(&self) -> Vec<String> {
        if self.excludes_enabled {
            self.excludes.clone()
        } else {
            Vec::new()
        }
    }
}
