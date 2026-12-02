//! View models the UI renders. **No I/O lives here.**
//!
//! `AppModel` is the single [`Entity`] every view observes. PR-108 replaces
//! the mock data with values pulled from `lodestone-core`; the shapes below are
//! what the views depend on, so keep them stable and additive.

use crate::routes::Route;
use crate::views::instance::InstanceTab;
use gpui_kit::{Context, EventEmitter};
use lodestone_types::{InstanceId, Loader, McVersion};
use std::path::PathBuf;

pub mod mock;

/// Identifies one instance in the library. Same value as the on-disk directory name.
pub type InstanceKey = InstanceId;

/// Seconds since the Unix epoch.
pub type UnixSeconds = i64;

/// What an instance is doing right now.
#[derive(Debug, Clone, PartialEq)]
pub enum InstanceState {
    Idle,
    /// Downloading/installing; `progress` is `0.0..=1.0`.
    Installing {
        progress: f32,
    },
    Running,
}

/// One card in the library grid.
#[derive(Debug, Clone, PartialEq)]
pub struct LibraryItem {
    pub key: InstanceKey,
    pub name: String,
    pub version: McVersion,
    pub loader: Loader,
    /// User-defined group; `None` lands in "Ungrouped".
    pub group: Option<String>,
    /// Thumbnail on disk, produced by the core. The UI never decodes or fetches images.
    pub icon: Option<PathBuf>,
    pub last_played: Option<UnixSeconds>,
    pub state: InstanceState,
}

impl LibraryItem {
    pub fn new(
        key: impl Into<InstanceKey>,
        name: impl Into<String>,
        version: impl Into<McVersion>,
        loader: Loader,
    ) -> Self {
        Self {
            key: key.into(),
            name: name.into(),
            version: version.into(),
            loader,
            group: None,
            icon: None,
            last_played: None,
            state: InstanceState::Idle,
        }
    }

    pub fn group(mut self, group: impl Into<String>) -> Self {
        self.group = Some(group.into());
        self
    }

    pub fn last_played(mut self, at: UnixSeconds) -> Self {
        self.last_played = Some(at);
        self
    }

    pub fn state(mut self, state: InstanceState) -> Self {
        self.state = state;
        self
    }
}

/// How the library grid is ordered inside each group.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortOrder {
    #[default]
    Name,
    LastPlayed,
}

/// The theme the user asked for; `System` follows the OS appearance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemePreference {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemePreference {
    pub const ALL: [ThemePreference; 3] = [
        ThemePreference::System,
        ThemePreference::Light,
        ThemePreference::Dark,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            ThemePreference::System => "System",
            ThemePreference::Light => "Light",
            ThemePreference::Dark => "Dark",
        }
    }
}

/// Launcher settings shown in the settings scaffold. Mock-backed until the core
/// persists them (PR-108); nothing is written to disk.
#[derive(Debug, Clone, PartialEq)]
pub struct SettingsModel {
    pub theme: ThemePreference,
    pub close_on_launch: bool,
    pub check_updates: bool,
    pub auto_java: bool,
    pub max_memory_mb: u32,
    pub jvm_args: String,
}

impl Default for SettingsModel {
    fn default() -> Self {
        Self {
            theme: ThemePreference::System,
            close_on_launch: false,
            check_updates: true,
            auto_java: true,
            max_memory_mb: 4096,
            jvm_args: String::new(),
        }
    }
}

/// Emitted when navigation changes, for tests and (later) analytics-free telemetry hooks.
#[derive(Debug, Clone, PartialEq)]
pub struct RouteChanged(pub Route);

/// Everything the shell renders.
pub struct AppModel {
    pub library: Vec<LibraryItem>,
    pub settings: SettingsModel,
    pub sort: SortOrder,
    /// "Now" for relative timestamps; injected so tests are deterministic.
    pub now: UnixSeconds,
    route: Route,
    history: Vec<Route>,
}

impl EventEmitter<RouteChanged> for AppModel {}

impl AppModel {
    pub fn new(library: Vec<LibraryItem>, now: UnixSeconds) -> Self {
        Self {
            library,
            settings: SettingsModel::default(),
            sort: SortOrder::default(),
            now,
            route: Route::Library,
            history: Vec::new(),
        }
    }

    /// 40 mock instances across groups and loaders (development, tests, screenshots).
    pub fn mock() -> Self {
        Self::new(mock::library(), mock::NOW)
    }

    /// Start on `route` instead of the library (previews and tests).
    pub fn with_route(mut self, route: Route) -> Self {
        self.route = route;
        self
    }

    /// Start with a theme preference (previews and tests).
    pub fn with_theme(mut self, theme: ThemePreference) -> Self {
        self.settings.theme = theme;
        self
    }

    /// An empty library, for the empty-state view.
    pub fn empty() -> Self {
        Self::new(Vec::new(), mock::NOW)
    }

    pub fn route(&self) -> &Route {
        &self.route
    }

    pub fn instance(&self, key: &InstanceKey) -> Option<&LibraryItem> {
        self.library.iter().find(|item| &item.key == key)
    }

    /// Switch to a top-level route (sidebar). Clears the back stack.
    pub fn go(&mut self, route: Route, cx: &mut Context<Self>) {
        if self.route == route && self.history.is_empty() {
            return;
        }
        self.history.clear();
        self.set_route(route, cx);
    }

    /// Open an instance's detail on its Overview tab; Esc returns to where you were.
    pub fn open_instance(&mut self, key: InstanceKey, cx: &mut Context<Self>) {
        let from = self.route.clone();
        if !matches!(from, Route::Instance(..)) {
            self.history.push(from);
        }
        self.set_route(Route::Instance(key, InstanceTab::OVERVIEW), cx);
    }

    /// Switch tabs inside the open instance (does not grow the back stack).
    pub fn set_instance_tab(&mut self, tab: InstanceTab, cx: &mut Context<Self>) {
        if let Route::Instance(key, _) = &self.route {
            let route = Route::Instance(key.clone(), tab);
            self.set_route(route, cx);
        }
    }

    /// Esc: leave the instance detail. Returns whether anything happened.
    pub fn back(&mut self, cx: &mut Context<Self>) -> bool {
        if !matches!(self.route, Route::Instance(..)) {
            return false;
        }
        let to = self.history.pop().unwrap_or(Route::Library);
        self.set_route(to, cx);
        true
    }

    fn set_route(&mut self, route: Route, cx: &mut Context<Self>) {
        if self.route != route {
            self.route = route.clone();
            cx.emit(RouteChanged(route));
        }
        cx.notify();
    }

    pub fn set_sort(&mut self, sort: SortOrder, cx: &mut Context<Self>) {
        if self.sort != sort {
            self.sort = sort;
            cx.notify();
        }
    }

    pub fn set_theme(&mut self, theme: ThemePreference, cx: &mut Context<Self>) {
        if self.settings.theme != theme {
            self.settings.theme = theme;
            cx.notify();
        }
    }

    /// Mock launch toggle until PR-108 wires the core: Idle ⇄ Running.
    pub fn toggle_running(&mut self, key: &InstanceKey, cx: &mut Context<Self>) {
        if let Some(item) = self.library.iter_mut().find(|item| &item.key == key) {
            item.state = match item.state {
                InstanceState::Idle => InstanceState::Running,
                InstanceState::Running => InstanceState::Idle,
                InstanceState::Installing { .. } => return,
            };
            cx.notify();
        }
    }
}

/// Human-friendly "3 days ago" for the card subtitle.
pub fn relative_time(then: Option<UnixSeconds>, now: UnixSeconds) -> String {
    let Some(then) = then else {
        return "Never played".into();
    };
    let secs = (now - then).max(0);
    let plural = |n: i64, unit: &str| {
        if n == 1 {
            format!("1 {unit} ago")
        } else {
            format!("{n} {unit}s ago")
        }
    };
    match secs {
        0..=59 => "Just now".into(),
        60..=3599 => plural(secs / 60, "minute"),
        3600..=86_399 => plural(secs / 3600, "hour"),
        86_400..=172_799 => "Yesterday".into(),
        172_800..=1_209_599 => plural(secs / 86_400, "day"),
        1_209_600..=5_183_999 => plural(secs / 604_800, "week"),
        _ => plural(secs / 2_592_000, "month"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_time_buckets() {
        let now = 10_000_000;
        assert_eq!(relative_time(None, now), "Never played");
        assert_eq!(relative_time(Some(now - 5), now), "Just now");
        assert_eq!(relative_time(Some(now - 120), now), "2 minutes ago");
        assert_eq!(relative_time(Some(now - 3600), now), "1 hour ago");
        assert_eq!(relative_time(Some(now - 90_000), now), "Yesterday");
        assert_eq!(relative_time(Some(now - 3 * 86_400), now), "3 days ago");
        assert_eq!(relative_time(Some(now - 21 * 86_400), now), "3 weeks ago");
        assert_eq!(relative_time(Some(now - 100 * 86_400), now), "3 months ago");
    }
}
