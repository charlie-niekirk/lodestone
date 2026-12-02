//! Open the app on mock data at a chosen theme/route — handy for screenshots.
//!
//! ```sh
//! cargo run -p lodestone-ui --example preview -- --theme light --route instance
//! ```
//! `--theme system|light|dark` (default system); `--route library|browse|settings|instance`.

use lodestone_ui::AppModel;
use lodestone_ui::model::ThemePreference;
use lodestone_ui::routes::Route;
use lodestone_ui::views::instance::InstanceTab;

fn main() {
    let mut args = std::env::args().skip(1);
    let (mut theme, mut route) = (ThemePreference::System, Route::Library);
    while let Some(arg) = args.next() {
        match (arg.as_str(), args.next().as_deref()) {
            ("--theme", Some("light")) => theme = ThemePreference::Light,
            ("--theme", Some("dark")) => theme = ThemePreference::Dark,
            ("--route", Some("browse")) => route = Route::Browse,
            ("--route", Some("settings")) => route = Route::Settings,
            ("--route", Some("instance")) => {
                route = Route::Instance("better-minecraft".into(), InstanceTab::OVERVIEW)
            }
            _ => {}
        }
    }
    lodestone_ui::run_with(AppModel::mock().with_theme(theme).with_route(route));
}
