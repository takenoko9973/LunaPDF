use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

pub(crate) const SCHEMA_VERSION: u32 = 3;
const MIN_ZOOM: f32 = 0.25;
const MAX_ZOOM: f32 = 4.0;
// 5エントリでコンパクトなエディタ履歴に収まり、保存容量も上限内に保てる。
pub(crate) const MAX_RECENT_ANNOTATION_COLORS: usize = 5;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
/// 保存対象となるUIセッション状態(schema 3)。
pub(crate) struct SessionState {
    pub(crate) schema_version: u32,
    pub(crate) restore_enabled: bool,
    pub(crate) sidebar_open: bool,
    pub(crate) sidebar_tab: SidebarTab,
    pub(crate) tabs: Vec<SessionTab>,
    pub(crate) layout: SessionLayout,
    #[serde(default)]
    pub(crate) recent_annotation_colors: Vec<[u8; 3]>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
/// 共有タブ列の表示順と、現在操作対象となるタブ。
pub(crate) struct SessionLayout {
    pub(crate) entries: Vec<SessionEntry>,
    pub(crate) active_tab: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", deny_unknown_fields)]
pub(crate) enum SessionEntry {
    Single {
        tab_index: usize,
    },
    Split {
        tab_indices: [usize; 2],
        direction: SplitDirection,
        ratio: f32,
        focused_tab: usize,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
/// 分割セット内の2文書を並べる方向。
pub(crate) enum SplitDirection {
    Horizontal,
    Vertical,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
/// 復元対象ファイルと表示状態。
pub(crate) struct SessionTab {
    pub(crate) path: PathBuf,
    pub(crate) view: SessionView,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
/// 1タブのページ位置・表示・ズーム。
pub(crate) struct SessionView {
    pub(crate) page_index: usize,
    pub(crate) page_x: f32,
    pub(crate) page_y: f32,
    pub(crate) display: DisplayMode,
    pub(crate) zoom_mode: ZoomMode,
    pub(crate) zoom: f32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
/// サイドバーで表示するタブ。
pub(crate) enum SidebarTab {
    Outline,
    Thumbnails,
    Highlights,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
/// ページ表示モード。
pub(crate) enum DisplayMode {
    Continuous,
    SinglePage,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
/// ズームの適用モード。
pub(crate) enum ZoomMode {
    Fixed,
    FitWidth,
    FitPage,
}

impl Default for SessionState {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            restore_enabled: true,
            sidebar_open: false,
            sidebar_tab: SidebarTab::Outline,
            tabs: Vec::new(),
            layout: SessionLayout {
                entries: Vec::new(),
                active_tab: None,
            },
            recent_annotation_colors: Vec::new(),
        }
    }
}

impl SessionState {
    /// UI状態の復元に使う前に永続化契約を検証する。
    pub(crate) fn validate(&self) -> Result<()> {
        if self.schema_version != SCHEMA_VERSION {
            bail!(
                "unsupported session schema version {} (expected {})",
                self.schema_version,
                SCHEMA_VERSION
            );
        }
        validate_tabs(&self.tabs)?;
        validate_layout(&self.layout, self.tabs.len())?;
        validate_recent_colors(&self.recent_annotation_colors)
    }
}

pub(crate) fn validate_tabs(tabs: &[SessionTab]) -> Result<()> {
    let mut paths = HashSet::with_capacity(tabs.len());
    for tab in tabs {
        validate_path(&tab.path)?;
        validate_view(&tab.view)?;
        if !paths.insert(tab.path.as_path()) {
            bail!(
                "session contains duplicate tab path: {}",
                tab.path.display()
            );
        }
    }
    Ok(())
}

fn validate_layout(layout: &SessionLayout, tab_count: usize) -> Result<()> {
    if tab_count == 0 {
        if !layout.entries.is_empty() || layout.active_tab.is_some() {
            bail!("an empty session must have no entries or active tab");
        }
        return Ok(());
    }
    let active = layout
        .active_tab
        .ok_or_else(|| anyhow::anyhow!("a nonempty session must have an active tab"))?;
    if active >= tab_count {
        bail!("active tab index {active} is out of range");
    }
    let mut membership = vec![0usize; tab_count];
    for entry in &layout.entries {
        match entry {
            SessionEntry::Single { tab_index } => {
                increment_membership(&mut membership, *tab_index)?
            }
            SessionEntry::Split {
                tab_indices,
                ratio,
                focused_tab,
                ..
            } => {
                if tab_indices[0] == tab_indices[1] {
                    bail!("a split entry must contain two different tabs");
                }
                if !tab_indices.contains(focused_tab) {
                    bail!("focused split tab must be a member of its entry");
                }
                if tab_indices.contains(&active) && *focused_tab != active {
                    bail!("the active split tab must match its focused member");
                }
                // 極端な比率は一方のPDF面を実質的に不可視にするため、復元時点で拒否する。
                if !ratio.is_finite() || !(0.1..=0.9).contains(ratio) {
                    bail!("split ratio must be finite and within 0.1..=0.9");
                }
                for tab_index in tab_indices {
                    increment_membership(&mut membership, *tab_index)?;
                }
            }
        }
    }
    if membership.iter().any(|count| *count != 1) {
        bail!("each tab must belong to exactly one tab entry");
    }
    Ok(())
}

pub(crate) fn increment_membership(membership: &mut [usize], tab_index: usize) -> Result<()> {
    let Some(count) = membership.get_mut(tab_index) else {
        bail!("tab index {tab_index} is out of range");
    };
    *count += 1;
    Ok(())
}

pub(crate) fn validate_recent_colors(colors: &[[u8; 3]]) -> Result<()> {
    if colors.len() > MAX_RECENT_ANNOTATION_COLORS {
        bail!("session contains more than {MAX_RECENT_ANNOTATION_COLORS} recent colors");
    }
    let mut unique = HashSet::with_capacity(colors.len());
    if colors.iter().any(|color| !unique.insert(*color)) {
        bail!("session contains duplicate recent colors");
    }
    Ok(())
}

fn validate_path(path: &Path) -> Result<()> {
    if !path.is_absolute() {
        bail!("session tab path is not absolute: {}", path.display());
    }
    if normalize_path(path) != path {
        bail!("session tab path is not normalized: {}", path.display());
    }
    Ok(())
}

fn validate_view(view: &SessionView) -> Result<()> {
    if !view.page_x.is_finite() || !(0.0..=1.0).contains(&view.page_x) {
        bail!("page_x anchor must be finite and within 0.0..=1.0");
    }
    if !view.page_y.is_finite() || !(0.0..=1.0).contains(&view.page_y) {
        bail!("page_y anchor must be finite and within 0.0..=1.0");
    }
    if !view.zoom.is_finite() || !(MIN_ZOOM..=MAX_ZOOM).contains(&view.zoom) {
        bail!("zoom must be finite and within {MIN_ZOOM}..={MAX_ZOOM}");
    }
    Ok(())
}

fn normalize_path(path: &Path) -> PathBuf {
    // ファイルの存在を要求せず、字句的な`.`と`..`要素だけを正規化する。
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if normalized
                    .components()
                    .next_back()
                    .is_some_and(|last| matches!(last, Component::Normal(_)))
                {
                    normalized.pop();
                }
            }
            _ => normalized.push(component.as_os_str()),
        }
    }
    normalized
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_directory() -> &'static Path {
        #[cfg(windows)]
        let directory = r"C:\documents";
        #[cfg(not(windows))]
        let directory = "/documents";
        Path::new(directory)
    }

    fn tab(path: PathBuf) -> SessionTab {
        SessionTab {
            path,
            view: SessionView {
                page_index: 2,
                page_x: 0.5,
                page_y: 0.25,
                display: DisplayMode::SinglePage,
                zoom_mode: ZoomMode::Fixed,
                zoom: 1.5,
            },
        }
    }

    fn one_tab_state(directory: &Path) -> SessionState {
        SessionState {
            tabs: vec![tab(directory.join("paper.pdf"))],
            layout: SessionLayout {
                entries: vec![SessionEntry::Single { tab_index: 0 }],
                active_tab: Some(0),
            },
            ..SessionState::default()
        }
    }

    #[test]
    fn default_and_empty_layout_are_schema_three() {
        let state = SessionState::default();
        assert_eq!(state.schema_version, 3);
        assert!(state.validate().is_ok());
        assert!(state.layout.entries.is_empty());
    }

    #[test]
    fn malformed_membership_focus_and_split_values_are_rejected() {
        let directory = test_directory();
        let mut state = one_tab_state(directory);
        state.layout.entries.clear();
        assert!(state.validate().is_err());
        state.layout.entries = vec![SessionEntry::Single { tab_index: 1 }];
        assert!(state.validate().is_err());
        state.layout.entries = vec![SessionEntry::Split {
            tab_indices: [0, 0],
            direction: SplitDirection::Vertical,
            ratio: 0.5,
            focused_tab: 0,
        }];
        assert!(state.validate().is_err());
        state.tabs.push(tab(directory.join("second.pdf")));
        state.layout.entries = vec![SessionEntry::Split {
            tab_indices: [0, 1],
            direction: SplitDirection::Vertical,
            ratio: 0.09,
            focused_tab: 0,
        }];
        assert!(state.validate().is_err());
        state.layout.entries = vec![SessionEntry::Split {
            tab_indices: [0, 1],
            direction: SplitDirection::Vertical,
            ratio: 0.5,
            focused_tab: 0,
        }];
        state.layout.active_tab = Some(1);
        assert!(state.validate().is_err());
    }

    #[test]
    fn paths_views_and_recent_colors_keep_existing_validation() {
        let directory = test_directory();
        let mut state = one_tab_state(directory);
        state.tabs[0].path = PathBuf::from("relative.pdf");
        assert!(state.validate().is_err());
        state.tabs[0].path = directory.join("folder/../paper.pdf");
        assert!(state.validate().is_err());
        state.tabs[0].path = directory.join("paper.pdf");
        state.tabs[0].view.zoom = 4.1;
        assert!(state.validate().is_err());
        state.tabs[0].view.zoom = 1.0;
        state.recent_annotation_colors = vec![[1, 2, 3], [1, 2, 3]];
        assert!(state.validate().is_err());
    }
}
