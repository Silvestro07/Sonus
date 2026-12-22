//! Questions to the user: one dialog at a time, with what to do when it is accepted.
use super::{App, text::tr};
use crate::Dialog;
use slint::ComponentHandle;
use std::rc::Rc;

pub type Accept = Rc<dyn Fn(&Rc<App>, &Dialog)>;

impl App {
    /// `fill` sets the texts; what is not set stays empty.
    pub fn open_dialog(&self, kind: &str, title: &str, fill: impl FnOnce(&Dialog), accept: impl Fn(&Rc<App>, &Dialog) + 'static) {
        let dialog = self.ui.global::<Dialog>();
        for clear in [Dialog::set_text, Dialog::set_confirm, Dialog::set_a, Dialog::set_b, Dialog::set_c, Dialog::set_note] { clear(&dialog, Default::default()); }
        dialog.set_danger(false);
        dialog.set_option(false);
        dialog.set_option_shown(false);
        dialog.set_picture(Default::default());
        *self.dialog_picture.borrow_mut() = None;
        dialog.set_title(title.into());
        fill(&dialog);
        *self.dialog_accept.borrow_mut() = Some(Rc::new(accept));
        dialog.set_kind(kind.into());
    }
    pub fn confirm(&self, title: &str, text: &str, button: &str, danger: bool, accept: impl Fn(&Rc<App>) + 'static) {
        self.open_dialog("confirm", title, |dialog| { dialog.set_text(text.into()); dialog.set_confirm(button.into()); dialog.set_danger(danger); }, move |app, _| accept(app));
    }
    pub fn ask_text(&self, title: &str, value: &str, hint: &str, accept: impl Fn(&Rc<App>, &str) + 'static) {
        self.open_dialog("text", title, |dialog| { dialog.set_a(value.into()); dialog.set_note(hint.into()); dialog.set_confirm(tr("Salva").into()); }, move |app, dialog| accept(app, dialog.get_a().trim()));
    }
    pub fn close_dialog(&self) { self.ui.global::<Dialog>().set_kind(Default::default()); *self.dialog_accept.borrow_mut() = None; self.focus(); }
    pub fn dialog_accepted(self: &Rc<Self>) {
        let accept = self.dialog_accept.borrow().clone();
        self.close_dialog();
        if let Some(accept) = accept { accept(self, &self.ui.global::<Dialog>()); }
    }
    pub(super) fn bind_dialogs(self: &Rc<Self>) {
        let dialog = self.ui.global::<Dialog>();
        dialog.on_accepted(self.hook(|app| app.dialog_accepted()));
        dialog.on_cancelled(self.hook(|app| app.close_dialog()));
        dialog.on_remove_picture(self.hook(|app| { *app.dialog_picture.borrow_mut() = Some(None); app.ui.global::<Dialog>().set_picture(Default::default()); }));
        dialog.on_choose_picture(self.hook(|app| {
            let covers = app.paths.covers();
            app.pick_file("Immagini", &["png", "jpg", "jpeg", "webp", "bmp"], move |app, path| {
                let covers = covers.clone();
                app.background(move || anyhow::Ok(sonus::files::save_cover(&covers, &std::fs::read(path)?)?.to_string_lossy().into_owned()), |app, saved| match saved {
                    Ok(saved) => {
                        if let Some(buffer) = super::pictures::decode(&saved, 400) { app.ui.global::<Dialog>().set_picture(slint::Image::from_rgba8(buffer)); }
                        *app.dialog_picture.borrow_mut() = Some(Some(saved));
                    }
                    Err(_) => app.toast_tr("Immagine non leggibile"),
                });
            });
        }));
    }
}
