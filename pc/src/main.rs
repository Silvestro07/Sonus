#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
#![recursion_limit = "256"]
slint::include_modules!();
mod app;

fn main() {
    if let Err(error) = app::run() {
        sonus::log!("[App] non si avvia: {error:#}");
        rfd::MessageDialog::new().set_level(rfd::MessageLevel::Error).set_title("Sonus").set_description(format!("Sonus non riesce ad avviarsi.\n\n{error:#}")).show();
        std::process::exit(1);
    }
}
