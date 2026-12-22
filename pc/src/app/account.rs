//! The account page and the quiet sync of playlists, favourites and listening time.
use super::{App, text::{tr, trf}};
use crate::{AccountPage, Nav};
use base64::{Engine as _, prelude::BASE64_STANDARD};
use slint::{ComponentHandle, SharedString};
use sonus::{account::{self, Account, Refused}, db::Database, link::random_name};
use std::{cell::{Cell, RefCell}, rc::Rc, sync::{Mutex, mpsc}, time::{Duration, Instant}};

const EVERY: Duration = Duration::from_secs(600);
#[derive(Default)]
pub struct State { account: RefCell<Option<Account>>, running: Cell<bool>, seen: Cell<i64>, changed: Cell<Option<Instant>>, next: Cell<Option<Instant>>, last: Cell<Option<f64>>, checked: Cell<Option<Instant>>, problem: RefCell<String> }

fn server() -> String { if cfg!(debug_assertions) && let Ok(server) = std::env::var("SONUS_ACCOUNTS") { return server; } sonus::config::ACCOUNTS.to_owned() }
fn explain(error: &anyhow::Error) -> String {
    let Some(refused) = error.downcast_ref::<Refused>() else { sonus::log!("[Account] {error:#}"); return tr("Non riesco a raggiungere il server: controlla la connessione"); };
    match refused.code.as_str() {
        "wrong" => tr("Nome o password sbagliati"),
        "name_taken" => tr("Questo nome è già preso: provane un altro"),
        "bad_name" => tr("Il nome può avere da 3 a 24 lettere, numeri, spazi, punti e trattini"),
        "too_many" => trf("Troppi tentativi: riprova tra {} minuti", &[&(refused.wait / 60 + 1).to_string()]),
        "signed_out" => tr("Accedi di nuovo per continuare a sincronizzare"),
        "full" | "too_big" => tr("Lo spazio dell'account è pieno"),
        code => { sonus::log!("[Account] {code}"); tr("Il server non risponde bene: riprova tra poco") }
    }
}
impl App {
    fn account_ui(&self) -> AccountPage<'_> { self.ui.global::<AccountPage>() }
    fn device(&self) -> String {
        let known = self.settings.borrow().text("deviceId").to_owned();
        if !known.is_empty() { return known; }
        let id = random_name(12);
        self.save_setting("deviceId", id.as_str());
        id
    }
    fn keep_account(&self, account: Option<Account>) {
        let text = account.as_ref().and_then(|account| account::protect(&serde_json::to_vec(account).ok()?, false).ok()).map(|data| BASE64_STANDARD.encode(data)).unwrap_or_default();
        self.save_setting("account", text);
        *self.account.account.borrow_mut() = account;
    }
    pub(super) fn bind_account(self: &Rc<Self>) {
        let ui = self.account_ui();
        self.ui.global::<Nav>().set_accounts(!server().is_empty());
        let saved = self.settings.borrow().text("account").to_owned();
        *self.account.account.borrow_mut() = BASE64_STANDARD.decode(saved).ok().filter(|data| !data.is_empty()).and_then(|data| serde_json::from_slice(&account::protect(&data, true).ok()?).ok());
        self.account.next.set(Some(Instant::now() + Duration::from_secs(3)));
        ui.on_submit(self.hook3(|app, name: SharedString, password: SharedString, code: SharedString| app.enter_account(&name, &password, &code)));
        ui.on_sync(self.hook(|app| app.sync_account()));
        ui.on_change_password(self.hook2(|app, old: SharedString, new: SharedString| app.change_password(&old, &new)));
        ui.on_log_out(self.hook(|app| app.confirm(&tr("Uscire dall'account?"), &tr("Le playlist e i preferiti restano su questo PC, ma non si sincronizzeranno più."), &tr("Disconnetti"), false, |app| {
            if let Some(account) = app.account.account.borrow().clone() { std::thread::spawn(move || if let Err(error) = account.logout(&server()) { sonus::log!("[Account] {error:#}"); }); }
            app.signed_out(String::new());
        })));
        ui.on_erase(self.hook1(|app, password: SharedString| app.confirm(&tr("Eliminare l'account?"), &tr("Playlist, preferiti e ascolti salvati online verranno cancellati per sempre. Quello che c'è su questo PC resta."), &tr("Elimina"), true, move |app| {
            let Some(name) = app.account.account.borrow().as_ref().map(|account| account.name.clone()) else { return };
            let password = password.to_string();
            app.account_ui().set_busy(true);
            app.background(move || account::erase(&server(), &name, &password), |app, done| { app.account_ui().set_busy(false); match done { Ok(()) => { app.signed_out(String::new()); app.toast_tr("Account eliminato"); } Err(error) => app.account_problem(&error) } });
        })));
        ui.on_copy_code(self.hook(|app| { let done = sonus::desktop::copy_text(&app.account_ui().get_code()).map_err(anyhow::Error::from); if app.checked(done).is_some() { app.toast_tr("Codice copiato"); } }));
        self.account_shown();
    }
    fn account_problem(self: &Rc<Self>, error: &anyhow::Error) { self.account_ui().set_problem(explain(error).into()); }
    fn enter_account(self: &Rc<Self>, name: &str, password: &str, code: &str) {
        let ui = self.account_ui();
        if ui.get_busy() { return; }
        let (mode, name, password, code) = (ui.get_mode(), name.trim().to_owned(), password.to_owned(), code.to_owned());
        if name.is_empty() || password.is_empty() || (mode == 2 && code.trim().is_empty()) { return ui.set_problem(tr("Compila tutti i campi").into()); }
        if mode != 0 && password.chars().count() < 8 { return ui.set_problem(tr("La password deve avere almeno 8 caratteri").into()); }
        ui.set_problem(Default::default());
        ui.set_busy(true);
        self.background(move || match mode { 0 => account::login(&server(), &name, &password).map(|account| (account, String::new())), 1 => account::register(&server(), &name, &password), _ => account::renew(&server(), &name, &code, true, &password) }, |app, done| {
            app.account_ui().set_busy(false);
            match done { Ok((account, code)) => { let done = app.db.borrow().forget_account(); app.checked(done); app.signed_in(account, code); } Err(error) => app.account_problem(&error) }
        });
    }
    fn signed_in(self: &Rc<Self>, account: Account, code: String) {
        if self.settings.borrow().text("profileName").is_empty() { self.save_setting("profileName", account.name.as_str()); self.room_shown(); }
        self.keep_account(Some(account));
        self.account_ui().set_code(code.into());
        self.account.problem.borrow_mut().clear();
        self.account_shown();
        self.sync_account();
        self.focus();
    }
    fn signed_out(self: &Rc<Self>, why: String) {
        let done = self.db.borrow().forget_account();
        self.checked(done);
        self.keep_account(None);
        self.account_ui().set_code(Default::default());
        self.account_ui().set_mode(0);
        self.account_ui().set_problem(why.into());
        self.account_shown();
        self.refresh_page(false);
    }
    fn change_password(self: &Rc<Self>, old: &str, new: &str) {
        let Some(name) = self.account.account.borrow().as_ref().map(|account| account.name.clone()) else { return };
        let ui = self.account_ui();
        if ui.get_busy() { return; }
        if new.chars().count() < 8 { return ui.set_problem(tr("La password deve avere almeno 8 caratteri").into()); }
        ui.set_problem(Default::default());
        ui.set_busy(true);
        let (old, new) = (old.to_owned(), new.to_owned());
        self.background(move || account::renew(&server(), &name, &old, false, &new), |app, done| {
            app.account_ui().set_busy(false);
            match done {
                Ok((mut account, code)) => { account.seen = app.account.account.borrow().as_ref().map_or(0, |old| old.seen); app.signed_in(account, code); app.toast_tr("Password cambiata"); }
                Err(error) => app.account_problem(&error),
            }
        });
    }
    /// Works on its own connection to the library, so the interface never waits.
    pub fn sync_account(self: &Rc<Self>) {
        let state = &self.account;
        if state.running.get() || server().is_empty() { return; }
        let Some(mut account) = state.account.borrow().clone() else { return };
        state.running.set(true);
        state.changed.set(None);
        state.next.set(Some(Instant::now() + EVERY));
        self.account_shown();
        let (paths, device) = (self.paths.clone(), self.device());
        self.background(move || { let done = Database::open(&paths).and_then(|db| account::sync(&server(), &mut account, &Mutex::new(db), &paths.covers(), &device)); (account, done) }, |app, (account, done)| {
            let state = &app.account;
            state.running.set(false);
            // Signed out or in again meanwhile
            if state.account.borrow().as_ref().is_none_or(|now| now.token != account.token) { return app.account_shown(); }
            match done {
                Ok(changed) => {
                    state.last.set(Some(sonus::db::now()));
                    state.problem.borrow_mut().clear();
                    if state.account.borrow().as_ref() != Some(&account) { app.keep_account(Some(account)); }
                    if changed { app.fill_covers(); app.start_shared(); app.refresh_playlists(); app.refresh_page(false); app.song_shown(); }
                }
                Err(error) => {
                    if error.downcast_ref::<Refused>().is_some_and(|refused| refused.code == "signed_out") { return app.signed_out(explain(&error)); }
                    *state.problem.borrow_mut() = explain(&error);
                }
            }
            app.account_shown();
        });
    }
    /// A few seconds after a change, and every ten minutes.
    pub(super) fn account_tick(self: &Rc<Self>) {
        let (state, now) = (&self.account, Instant::now());
        if state.account.borrow().is_none() || state.running.get() || state.checked.get().is_some_and(|checked| now - checked < Duration::from_secs(1)) { return; }
        state.checked.set(Some(now));
        let changes = self.db.borrow().changes();
        if state.seen.replace(changes) != changes { state.changed.set(Some(now)); }
        if state.changed.get().is_some_and(|changed| now - changed > Duration::from_secs(4)) || state.next.get().is_some_and(|next| now > next) { self.sync_account(); }
        if self.page() == "account" { self.account_shown(); }
    }
    /// The last changes, before the program ends.
    pub(super) fn last_sync(&self) {
        let Some(mut account) = self.account.account.borrow().clone().filter(|_| !server().is_empty() && !self.account.running.get()) else { return };
        let (paths, device, (done, wait)) = (self.paths.clone(), self.device(), mpsc::channel());
        std::thread::spawn(move || { let _ = Database::open(&paths).and_then(|db| account::sync(&server(), &mut account, &Mutex::new(db), &paths.covers(), &device)); let _ = done.send(()); });
        let _ = wait.recv_timeout(Duration::from_secs(4));
    }
    pub fn account_shown(&self) {
        let (ui, state) = (self.account_ui(), &self.account);
        let name = state.account.borrow().as_ref().map(|account| account.name.clone()).unwrap_or_default();
        ui.set_name(name.as_str().into());
        self.ui.global::<Nav>().set_account(name.into());
        let problem = state.problem.borrow().clone();
        ui.set_failed(!problem.is_empty());
        ui.set_syncing(state.running.get());
        ui.set_status(if state.running.get() { tr("Sincronizzo...") } else if !problem.is_empty() { problem } else { state.last.get().map_or_else(|| tr("In attesa"), |last| trf("Sincronizzato {}", &[&super::text::ago(last)])) }.into());
    }
    #[cfg(debug_assertions)]
    pub fn debug_account(&self) -> String { let ui = self.account_ui(); format!("name={:?} status={:?} problem={:?} code={} playlists={}", ui.get_name(), ui.get_status(), ui.get_problem(), ui.get_code().len(), self.db.borrow().playlists().unwrap_or_default().len()) }
}
