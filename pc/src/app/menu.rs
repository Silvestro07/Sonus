//! The right-click menus and the short messages.
use super::{App, text::tr};
use crate::{MenuEntry, Popup};
use slint::{ComponentHandle, Image, ModelRc, VecModel};
use std::{rc::Rc, time::Duration};

pub type Action = Rc<dyn Fn(&Rc<App>)>;
pub struct Entry { shown: MenuEntry, action: Option<Action> }

macro_rules! icon { ($name:literal) => { slint::Image::load_from_svg_data(include_bytes!(concat!("../../ui/icons/", $name, ".svg"))).unwrap_or_default() } }
pub(crate) use icon;

pub fn entry(icon: Image, text: &str, action: impl Fn(&Rc<App>) + 'static) -> Entry { Entry { shown: MenuEntry { text: text.into(), icon, ..Default::default() }, action: Some(Rc::new(action)) } }
pub fn line() -> Entry { Entry { shown: MenuEntry { separator: true, ..Default::default() }, action: None } }
impl Entry {
    pub fn danger(mut self) -> Self { self.shown.danger = true; self }
    pub fn checked(mut self, checked: bool) -> Self { self.shown.checked = checked; self }
    pub fn more(mut self) -> Self { self.shown.more = true; self }
}

impl App {
    pub fn open_menu(&self, title: &str, x: f32, y: f32, entries: Vec<Entry>) {
        let mut actions = Vec::new();
        let shown: Vec<MenuEntry> = entries.into_iter().map(|mut entry| { entry.shown.id = actions.len().to_string().into(); actions.push(entry.action); entry.shown }).collect();
        *self.menu_actions.borrow_mut() = actions;
        self.menu_place.set((x, y));
        let popup = self.ui.global::<Popup>();
        popup.set_menu(ModelRc::new(VecModel::from(shown)));
        popup.set_menu_title(title.into());
        popup.set_menu_x(x);
        popup.set_menu_y(y);
        popup.set_menu_open(true);
    }
    pub fn menu_chosen(self: &Rc<Self>, id: &str) {
        let action = id.parse::<usize>().ok().and_then(|index| self.menu_actions.borrow().get(index).cloned().flatten());
        if let Some(action) = action { action(self); }
    }
    pub fn toast(self: &Rc<Self>, text: &str) {
        let popup = self.ui.global::<Popup>();
        popup.set_toast(text.into());
        popup.set_toast_shown(true);
        let app = Rc::downgrade(self);
        self.toast_timer.start(slint::TimerMode::SingleShot, Duration::from_millis(1800 + text.chars().count() as u64 * 35), move || if let Some(app) = app.upgrade() { app.ui.global::<Popup>().set_toast_shown(false); });
    }
    pub fn toast_tr(self: &Rc<Self>, text: &str) { self.toast(&tr(text)); }
}
