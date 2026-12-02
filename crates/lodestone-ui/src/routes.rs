//! Navigation: [`Route`] and the **sidebar route registry**.
//!
//! # Adding a sidebar page (one line)
//!
//! 1. Create `views/<feature>/mod.rs` with a view and a `pub const ROUTE: RouteEntry`.
//! 2. Append `<feature>::ROUTE` to [`ROUTES`] below.
//!
//! That is the whole registration. The sidebar button, its tooltip, the
//! `⌘1..⌘9` shortcut and view construction all derive from the entry. A feature
//! that needs its own [`Route`] variant may add one (additive), but the generic
//! [`Route::Page`] with a [`PageId`] is enough for most pages.
//!
//! The other two registries live beside the views they extend:
//! [`crate::views::instance::INSTANCE_TABS`] and
//! [`crate::views::settings::SETTINGS_SECTIONS`].

use crate::model::{AppModel, InstanceKey};
use crate::views::instance::InstanceTab;
use crate::views::{browse, library, settings};
use gpui_kit::assets::IconName;
use gpui_kit::{AnyView, App, Entity, Window};

/// Stable identifier for a feature page that has no dedicated [`Route`] variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PageId(pub &'static str);

/// Where the user is.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Route {
    /// The instance grid (home).
    Library,
    /// One instance's detail page on a given tab.
    Instance(InstanceKey, InstanceTab),
    /// Content discovery (Modrinth / CurseForge).
    Browse,
    Settings,
    /// A feature registered in [`ROUTES`] without its own variant.
    Page(PageId),
}

impl Route {
    /// The [`RouteEntry::section`] that owns this route. Instance detail belongs to
    /// the library, so the Library button stays highlighted while inside it.
    pub fn section(&self) -> &'static str {
        match self {
            Route::Library | Route::Instance(..) => "library",
            Route::Browse => "browse",
            Route::Settings => "settings",
            Route::Page(PageId(id)) => id,
        }
    }
}

/// Which end of the icon rail an entry sits on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placement {
    /// Top group.
    Main,
    /// Bottom group, above/below the accounts button.
    Footer,
}

/// One sidebar destination.
pub struct RouteEntry {
    /// Unique, stable id; also the element id suffix (`nav-<section>`).
    pub section: &'static str,
    pub label: &'static str,
    pub icon: IconName,
    pub placement: Placement,
    /// The route the sidebar button navigates to.
    pub route: fn() -> Route,
    /// Builds the view once; the shell caches it while the app runs.
    pub build: fn(&Entity<AppModel>, &mut Window, &mut App) -> AnyView,
}

/// **Sidebar route registry.** One line per feature, in sidebar order
/// (`⌘1` is the first entry, `⌘2` the second, …).
// One entry per line with a trailing comma, so parallel PRs append lines without
// conflicting; `rustfmt::skip` stops rustfmt from collapsing the list.
#[rustfmt::skip]
pub static ROUTES: &[RouteEntry] = &[
    library::ROUTE,
    browse::ROUTE,
    settings::ROUTE,
];

/// The registered entry that owns `section`.
pub fn entry(section: &str) -> Option<&'static RouteEntry> {
    ROUTES.iter().find(|entry| entry.section == section)
}

/// Entries in the order they appear on the rail: main group first, then footer.
pub fn rail_order() -> impl Iterator<Item = &'static RouteEntry> {
    let main = ROUTES.iter().filter(|e| e.placement == Placement::Main);
    let footer = ROUTES.iter().filter(|e| e.placement == Placement::Footer);
    main.chain(footer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn sections_are_unique_and_resolvable() {
        let mut seen = HashSet::new();
        for entry in ROUTES {
            assert!(seen.insert(entry.section), "duplicate {}", entry.section);
            assert_eq!(((entry.route)()).section(), entry.section);
        }
    }
}
