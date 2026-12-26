//! Locking the program: the screen that asks for the login, and the window that
//! manages users, recovery sticks and the recovery code.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use audio_engine::DeckState;
use eframe::egui::{
    self, Align, Button, CentralPanel, Color32, ComboBox, Context, Key, Layout, Rect, RichText,
    ScrollArea, Sense, TextEdit, Ui, Vec2, ViewportCommand,
};

use qrcodegen::{QrCode, QrCodeEcc};

use crate::login::{Login, MIN_PASSWORD, Way, random};
use crate::player::clock;
use crate::second_factor::SecondFactor;
use crate::sticks::{Plugged, Sticks};
use crate::ui::App;

const WIDTH: f32 = 380.0;

#[derive(Default)]
enum Page {
    /// Name and password, or a stick.
    #[default]
    Enter,
    /// Forgotten: the code, or any stick.
    Forgotten,
    /// The way back in has been proven, a new password comes next.
    Reset {
        by_code: bool,
    },
    /// The very first user.
    First,
    /// Shows the new code. What it belongs to only counts once it is written down.
    Code {
        login: Box<Login>,
        code: String,
        user: String,
        noted: bool,
    },
    Manage,
    AddUser,
    SetPassword(String),
    /// Switches on the second factor, once the phone shows the right digits.
    Phone {
        user: String,
        factor: SecondFactor,
    },
}

#[derive(Default)]
pub struct LockWindow {
    open: bool,
    page: Page,
    user: String,
    password: String,
    repeated: String,
    code: String,
    digits: String,
    /// The phone is gone as well.
    without_phone: bool,
    stick_name: String,
    /// What waits for a second click because it cannot be undone.
    asking: Option<Final>,
    message: Option<String>,
    pub(crate) sticks: Sticks,
    /// Id of the stick that somebody logged in with.
    logged_in_with: Option<String>,
    /// That stick is gone, and nobody has said yet what this means.
    unplugged: bool,
    /// Ids of sticks that do not log in by themselves until they have been out.
    held_back: Vec<String>,
    /// Locked by hand. Whatever is still plugged in then is to be held back.
    hold_back: bool,
}

#[derive(Debug, Clone, PartialEq)]
enum Final {
    Lost(String),
    RemoveUser(String),
    NoSecond(String),
    RemoveLogin,
}

impl LockWindow {
    /// Nothing that was typed stays behind.
    fn go(&mut self, page: Page) {
        self.page = page;
        self.user.clear();
        self.password.clear();
        self.repeated.clear();
        self.code.clear();
        self.digits.clear();
        self.without_phone = false;
        self.asking = None;
        self.message = None;
    }

    fn close(&mut self) {
        self.go(Page::Enter);
        self.open = false;
    }

    fn say(&mut self, result: Result<(), String>) {
        self.message = result.err();
    }

    fn new_password(&self) -> Result<&str, String> {
        if self.password == self.repeated {
            Ok(&self.password)
        } else {
            Err("Die beiden Passwörter sind verschieden.".into())
        }
    }

    fn password_fields(&mut self, ui: &mut Ui) -> bool {
        field(ui, "Neues Passwort", &mut self.password, true);
        let done = field(ui, "Passwort wiederholen", &mut self.repeated, true);
        ui.weak(format!("Mindestens {MIN_PASSWORD} Zeichen."));
        done
    }
}

/// `true` if the user pressed Enter in it.
fn field(ui: &mut Ui, label: &str, text: &mut String, secret: bool) -> bool {
    let label = ui.label(label);
    let edit = TextEdit::singleline(text)
        .password(secret)
        .desired_width(f32::INFINITY);
    let response = ui.add(edit).labelled_by(label.id);
    response.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter))
}

fn now_s() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.unwrap_or_default().as_secs()
}

fn draw_qr(ui: &mut Ui, text: &str) {
    const MODULE: f32 = 5.0;
    /// Scanners need an empty border.
    const BORDER: i32 = 4;
    let Ok(code) = QrCode::encode_text(text, QrCodeEcc::Medium) else {
        return; // Too long; the key can still be typed.
    };
    let side = (code.size() + 2 * BORDER) as f32 * MODULE;
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(side), Sense::hover());
    // In these colours whatever the theme is.
    ui.painter().rect_filled(rect, 0.0, Color32::WHITE);
    for y in 0..code.size() {
        for x in (0..code.size()).filter(|x| code.get_module(*x, y)) {
            let at = Vec2::new((x + BORDER) as f32, (y + BORDER) as f32) * MODULE;
            let module = Rect::from_min_size(rect.min + at, Vec2::splat(MODULE));
            ui.painter().rect_filled(module, 0.0, Color32::BLACK);
        }
    }
}

fn seconds(wait: Duration) -> String {
    format!("Zu viele Fehler. Weiter in {} s.", wait.as_secs() + 1)
}

impl App {
    pub(crate) fn lock_button(&mut self, ui: &mut Ui) {
        if self.session.lock().login().is_none() {
            if !self.session.show_mode() && ui.button("Sperre").clicked() {
                self.lock.go(Page::First);
                self.lock.open = true;
            }
            return;
        }
        let hint = "Die Show läuft weiter. Blackout geht auch gesperrt.";
        if self.session.show_mode() {
            if ui.button("Sperren").on_hover_text(hint).clicked() {
                self.lock_now();
            }
            return;
        }
        ui.menu_button("Sperre", |ui| {
            if let Some(user) = self.session.lock().user() {
                ui.weak(format!("Angemeldet: {user}"));
            }
            if ui.button("Jetzt sperren").on_hover_text(hint).clicked() {
                self.lock_now();
            }
            if ui.button("Benutzer und Sticks").clicked() {
                self.lock.go(Page::Enter);
                self.lock.open = true;
            }
        });
    }

    fn lock_now(&mut self) {
        self.finish_edits();
        // Otherwise a note played while it is locked would be assigned.
        self.learn(None);
        self.lock.close();
        self.lock.logged_in_with = None;
        self.lock.unplugged = false;
        self.lock.hold_back = true;
        self.lock.sticks.look_again();
        self.session.with_lock(|lock| lock.lock());
    }

    /// A stick logs in by itself when it is plugged in. When it is pulled out, only
    /// a question comes up: the port may be broken.
    pub(crate) fn follow_sticks(&mut self) {
        let lock = &mut self.lock;
        let Some(login) = self.session.lock().login() else {
            lock.logged_in_with = None;
            return;
        };
        let valid = |id: &String| login.sticks().iter().any(|s| s.id == *id && !s.is_lost());
        lock.logged_in_with.take_if(|id| !valid(id));
        let locked = self.session.lock().is_locked();
        let needed = if locked {
            login.sticks().iter().any(|s| !s.is_lost())
        } else {
            lock.logged_in_with.is_some()
        };
        if !needed {
            return;
        }
        let plugged = lock.sticks.plugged().to_vec();
        if !lock.sticks.has_looked() {
            return;
        }
        if !locked {
            let id = lock.logged_in_with.as_ref();
            lock.unplugged = id.is_some_and(|id| !lock.sticks.holds(id));
            return;
        }
        if std::mem::take(&mut lock.hold_back) {
            let keys = plugged.iter().flat_map(|p| &p.keys);
            lock.held_back = keys.map(|key| key.id.clone()).collect();
        }
        let sticks = &lock.sticks;
        lock.held_back.retain(|id| sticks.holds(id));
        // Whoever forgot the password wants to use the stick for a new one.
        if !matches!(lock.page, Page::Enter) {
            return;
        }
        for stick in plugged {
            let Some(known) = login.stick_of(&stick.keys).filter(|s| !s.is_lost()) else {
                continue;
            };
            let id = known.id.clone();
            if lock.held_back.contains(&id) {
                continue;
            }
            match login.check_keys(&stick.keys) {
                Ok(user) => return self.entered(user, Some(id)),
                Err(error) => {
                    // Not again and again.
                    lock.held_back.push(id);
                    lock.message = Some(error);
                }
            }
        }
    }

    /// Stands in nobody's way: the show, blackout and all other controls go on.
    /// Without an answer everything stays as it is.
    pub(crate) fn unplugged_question(&mut self, ui: &Ui, top: f32) {
        let lock = &self.lock;
        let Some(id) = lock.logged_in_with.as_ref().filter(|_| lock.unplugged) else {
            return;
        };
        let login = self.session.lock().login();
        let stick = login.and_then(|l| l.sticks().iter().find(|s| s.id == *id));
        let name = stick.map(|s| s.name.clone()).unwrap_or_default();
        let (mut leave, mut stay) = (false, false);
        egui::Window::new("Stick ausgesteckt")
            .collapsible(false)
            .resizable(false)
            .order(egui::Order::Foreground)
            .anchor(egui::Align2::CENTER_TOP, [0.0, top + 10.0])
            .show(ui.ctx(), |ui| {
                ui.label(format!(
                    "„{name}“ ist nicht mehr eingesteckt. Abmelden und sperren?"
                ));
                ui.weak("Die Show läuft in jedem Fall weiter.");
                ui.horizontal(|ui| {
                    leave = ui.button("Ja, abmelden").clicked();
                    stay = ui.button("Nein, angemeldet bleiben").clicked();
                });
            });
        if leave {
            self.lock_now();
        } else if stay {
            // A loose contact must not ask over and over.
            self.lock.logged_in_with = None;
            self.lock.unplugged = false;
        }
    }

    /// Closing the window would end the show.
    pub(crate) fn stay_open_while_locked(&mut self, ctx: &Context) {
        if !self.session.lock().is_locked() || !ctx.input(|i| i.viewport().close_requested()) {
            return;
        }
        let armed = self.session.control().rig.engine.is_armed();
        if armed || self.player_status().state == DeckState::Playing {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            let text = "Während der Show lässt sich das Fenster nur entsperrt schließen.";
            self.lock.message = Some(text.into());
        }
    }

    pub(crate) fn lock_screen(&mut self, ui: &mut Ui) {
        CentralPanel::default().show(ui, |ui| {
            ScrollArea::vertical().show(ui, |ui| {
                ui.add_space((ui.available_height() * 0.15).min(100.0));
                ui.vertical_centered(|ui| {
                    ui.label(RichText::new("OpenLaser ist gesperrt").size(28.0).strong());
                    ui.add_space(4.0);
                    ui.weak(self.what_is_playing());
                    ui.add_space(20.0);
                    ui.allocate_ui_with_layout(
                        Vec2::new(WIDTH, 0.0),
                        Layout::top_down(Align::Min),
                        |ui| {
                            ui.set_width(WIDTH);
                            self.login_page(ui);
                        },
                    );
                    ui.add_space(20.0);
                    ui.weak("Die Show läuft gesperrt weiter. Esc schaltet die Laser dunkel.");
                });
            });
        });
    }

    fn what_is_playing(&self) -> String {
        let status = self.player_status();
        match status.song {
            Some(song) if status.state == DeckState::Playing => {
                let title = self.session.song_title(song);
                format!("Es läuft: {title}, {}", clock(status.position_s))
            }
            _ => "Es läuft kein Song.".into(),
        }
    }

    /// The window never covers the blackout button, which ends at `top`.
    pub(crate) fn login_window(&mut self, ui: &Ui, top: f32) {
        if !self.lock.open {
            return;
        }
        let mut open = true;
        let mut area = ui.ctx().content_rect();
        area.min.y = top;
        egui::Window::new("Sperre mit Login")
            .open(&mut open)
            // As high as the page, and never higher than the space there is.
            .resizable(false)
            .default_pos([420.0, top + 30.0])
            .constrain_to(area)
            .show(ui.ctx(), |ui| {
                ui.set_width(WIDTH);
                let height = area.height() - 80.0;
                ScrollArea::vertical()
                    .max_height(height)
                    .min_scrolled_height(height)
                    .show(ui, |ui| self.login_page(ui));
            });
        if !open {
            self.lock.close();
        }
    }

    fn login_page(&mut self, ui: &mut Ui) {
        ui.spacing_mut().item_spacing.y = 8.0;
        // Taken out, because the pages change it.
        match std::mem::take(&mut self.lock.page) {
            Page::Enter => self.enter_page(ui),
            Page::Forgotten => {
                self.lock.page = Page::Forgotten;
                self.forgotten_page(ui);
            }
            Page::Reset { by_code } => {
                self.lock.page = Page::Reset { by_code };
                self.reset_page(ui, by_code);
            }
            Page::First => {
                self.lock.page = Page::First;
                self.first_page(ui);
            }
            Page::Code {
                login,
                code,
                user,
                noted,
            } => self.code_page(ui, login, code, user, noted),
            Page::Manage => {
                self.lock.page = Page::Manage;
                self.manage_page(ui);
            }
            Page::AddUser => {
                self.lock.page = Page::AddUser;
                self.user_page(ui, None);
            }
            Page::SetPassword(user) => {
                self.lock.page = Page::SetPassword(user.clone());
                self.user_page(ui, Some(user));
            }
            Page::Phone { user, factor } => self.phone_page(ui, user, factor),
        }
        if let Some(message) = &self.lock.message {
            ui.colored_label(ui.visuals().error_fg_color, message);
        }
    }

    /// Whoever got this far is known.
    fn entered(&mut self, user: String, stick: Option<String>) {
        if self.session.lock().is_locked() {
            self.lock.close();
            self.lock.logged_in_with = stick;
            self.lock.unplugged = false;
            self.session.with_lock(|lock| lock.unlock(user));
        } else {
            self.lock.go(Page::Manage);
            self.lock.user = user;
        }
    }

    fn enter_page(&mut self, ui: &mut Ui) {
        let locked = self.session.lock().is_locked();
        if !locked {
            ui.label("Zum Verwalten bitte noch einmal anmelden.");
        }
        field(ui, "Benutzername", &mut self.lock.user, false);
        let enter = field(ui, "Passwort", &mut self.lock.password, true);
        let login = self.session.lock().login();
        let mut enter = enter;
        if login.is_some_and(|l| l.users().any(|user| l.has_second(user))) {
            let label = "Code der Authenticator-App (falls eingerichtet)";
            enter |= field(ui, label, &mut self.lock.digits, false);
        }
        let wait = self.session.lock().wait(Way::Password);
        let text = if locked { "Entsperren" } else { "Anmelden" };
        let button = ui.add_enabled(wait.is_none(), Button::new(text));
        if wait.is_none() && (enter || button.clicked()) {
            let password = std::mem::take(&mut self.lock.password);
            let digits = std::mem::take(&mut self.lock.digits);
            let user = self.lock.user.clone();
            match self
                .session
                .with_lock(|lock| lock.check_password(&user, &password, &digits, now_s()))
            {
                Ok(user) => return self.entered(user, None),
                Err(error) => self.lock.message = Some(error),
            }
        }
        if let Some(wait) = wait {
            ui.weak(seconds(wait));
        }
        ui.separator();
        if let Some(stick) = self.stick_buttons(ui, "Mit Stick anmelden") {
            match self.check_stick(&stick) {
                Ok(user) => {
                    let login = self.session.lock().login();
                    let known = login.and_then(|l| l.stick_of(&stick.keys));
                    let id = known.map(|s| s.id.clone());
                    return self.entered(user, id);
                }
                Err(error) => self.lock.message = Some(error),
            }
        }
        if locked && ui.button("Passwort vergessen").clicked() {
            self.lock.go(Page::Forgotten);
        }
    }

    /// Offers every stick that is plugged in and was set up here.
    fn stick_buttons(&mut self, ui: &mut Ui, text: &str) -> Option<Plugged> {
        let login = self.session.lock().login()?;
        let (mut chosen, mut any) = (None, false);
        for plugged in self.lock.sticks.plugged() {
            let Some(stick) = login.stick_of(&plugged.keys) else {
                continue;
            };
            any = true;
            if stick.is_lost() {
                ui.label(format!(
                    "Der Stick „{}“ ist als verloren gemeldet und gilt nicht mehr.",
                    stick.name
                ));
            } else if ui.button(format!("{text}: {}", stick.name)).clicked() {
                chosen = Some(plugged.clone());
            }
        }
        if !any {
            ui.weak("Oder einen eingerichteten Stick einstecken.");
        }
        chosen
    }

    fn check_stick(&self, stick: &Plugged) -> Result<String, String> {
        let login = self.session.lock().login();
        login
            .ok_or("Es gibt keinen Login.")?
            .check_keys(&stick.keys)
    }

    fn forgotten_page(&mut self, ui: &mut Ui) {
        ui.strong("Passwort neu setzen");
        ui.label("Das geht mit jedem eingerichteten Stick, auch mit dem eines anderen Benutzers, oder mit dem Wiederherstellungscode.");
        if let Some(stick) = self.stick_buttons(ui, "Stick benutzen") {
            match self.check_stick(&stick) {
                Ok(user) => return self.start_reset(false, user),
                Err(error) => self.lock.message = Some(error),
            }
        }
        ui.separator();
        let enter = field(ui, "Wiederherstellungscode", &mut self.lock.code, false);
        let wait = self.session.lock().wait(Way::Code);
        let button = ui.add_enabled(wait.is_none(), Button::new("Code prüfen"));
        if wait.is_none() && (enter || button.clicked()) {
            let code = self.lock.code.clone();
            match self.session.with_lock(|lock| lock.check_code(&code)) {
                Ok(()) => {
                    let login = self.session.lock().login();
                    let first = login.and_then(|l| l.users().next());
                    return self.start_reset(true, first.unwrap_or_default().to_owned());
                }
                Err(error) => self.lock.message = Some(error),
            }
        }
        if let Some(wait) = wait {
            ui.weak(seconds(wait));
        }
        if ui.button("Zurück").clicked() {
            self.lock.go(Page::Enter);
        }
    }

    fn start_reset(&mut self, by_code: bool, user: String) {
        self.lock.go(Page::Reset { by_code });
        self.lock.user = user;
    }

    fn user_choice(&mut self, ui: &mut Ui) {
        let Some(login) = self.session.lock().login() else {
            return;
        };
        ComboBox::from_label("Benutzer")
            .selected_text(&self.lock.user)
            .show_ui(ui, |ui| {
                for user in login.users() {
                    ui.selectable_value(&mut self.lock.user, user.to_owned(), user);
                }
            });
    }

    fn reset_page(&mut self, ui: &mut Ui, by_code: bool) {
        ui.strong("Neues Passwort festlegen");
        self.user_choice(ui);
        let enter = self.lock.password_fields(ui);
        let login = self.session.lock().login();
        if login.is_some_and(|l| l.has_second(&self.lock.user)) {
            let text = "2FA ausschalten, das Handy ist auch weg";
            ui.checkbox(&mut self.lock.without_phone, text);
        }
        if ui.button("Passwort speichern").clicked() || enter {
            let result = self.reset(by_code);
            self.lock.say(result);
        }
        if ui.button("Abbrechen").clicked() {
            self.lock.go(Page::Enter);
        }
    }

    fn reset(&mut self, by_code: bool) -> Result<(), String> {
        let user = self.lock.user.clone();
        let login = self.session.lock().login().cloned();
        let mut login = login.ok_or("Es gibt keinen Login.")?;
        login.set_password(&user, self.lock.new_password()?)?;
        if self.lock.without_phone {
            login.set_second(&user, None);
        }
        if by_code {
            // Used up. The new one has to be seen before the old one goes.
            let code = login.renew_code()?;
            self.show_code(login, code, user);
        } else {
            self.lock.close();
            self.session.with_lock(|lock| {
                lock.set_login(Some(login));
                lock.unlock(user);
            });
        }
        Ok(())
    }

    fn first_page(&mut self, ui: &mut Ui) {
        if !self.session.can_keep_login() {
            ui.label("Ohne Library lässt sich kein Login speichern.");
            return;
        }
        ui.label("Mit einem Login lässt sich OpenLaser sperren. Nach jedem Start ist es dann gesperrt, bis sich jemand anmeldet.");
        field(ui, "Benutzername", &mut self.lock.user, false);
        let enter = self.lock.password_fields(ui);
        if ui.button("Weiter").clicked() || enter {
            let new = self.lock.new_password();
            match new.and_then(|password| Login::new(&self.lock.user, password)) {
                Ok((login, code)) => {
                    let user = login.users().next().unwrap_or_default().to_owned();
                    self.show_code(login, code, user);
                }
                Err(error) => self.lock.message = Some(error),
            }
        }
    }

    fn show_code(&mut self, login: Login, code: String, user: String) {
        self.lock.go(Page::Code {
            login: Box::new(login),
            code,
            user,
            noted: false,
        });
    }

    fn code_page(
        &mut self,
        ui: &mut Ui,
        login: Box<Login>,
        code: String,
        user: String,
        mut noted: bool,
    ) {
        ui.strong("Neuer Wiederherstellungscode");
        ui.label("Bitte aufschreiben und sicher aufbewahren. Er wird nur jetzt angezeigt. Damit lässt sich jedes Passwort neu setzen, auch ohne Stick.");
        ui.label(RichText::new(&code).monospace().size(22.0).strong());
        if ui.button("Kopieren").clicked() {
            ui.ctx().copy_text(code.clone());
        }
        ui.checkbox(&mut noted, "Ich habe den Code aufgeschrieben");
        let done = ui.add_enabled(noted, Button::new("Fertig")).clicked();
        if ui.button("Abbrechen").clicked() {
            // Nothing has changed yet.
            self.lock.close();
        } else if done {
            let locked = self.session.lock().is_locked();
            self.session.with_lock(|lock| {
                lock.set_login(Some(*login));
                lock.unlock(user.clone());
            });
            if locked {
                self.lock.close();
            } else {
                self.lock.go(Page::Manage);
                self.lock.user = user;
            }
        } else {
            self.lock.page = Page::Code {
                login,
                code,
                user,
                noted,
            };
        }
    }

    /// Changes the login without locking anybody out.
    fn edit_login(&mut self, edit: impl FnOnce(&mut Login) -> Result<(), String>) {
        let Some(mut login) = self.session.lock().login().cloned() else {
            return;
        };
        let result = edit(&mut login);
        if result.is_ok() {
            self.session.with_lock(|lock| lock.set_login(Some(login)));
        }
        self.lock.say(result);
    }

    fn manage_page(&mut self, ui: &mut Ui) {
        let Some(login) = self.session.lock().login().cloned() else {
            return self.lock.close();
        };
        ui.heading("Benutzer");
        let users: Vec<_> = login.users().map(str::to_owned).collect();
        let mut done = None;
        for user in &users {
            ui.horizontal_wrapped(|ui| {
                ui.label(user);
                if ui.button("Neues Passwort").clicked() {
                    done = Some(Page::SetPassword(user.clone()));
                }
                if login.has_second(user) {
                    let off = Final::NoSecond(user.clone());
                    let hint = "Danach reicht das Passwort allein.";
                    self.final_button(ui, "2FA ausschalten", hint, off);
                } else if ui
                    .button("2FA einschalten")
                    .on_hover_text("Fragt zusätzlich zum Passwort nach einem Code vom Handy.")
                    .clicked()
                {
                    match random() {
                        Ok(secret) => {
                            let factor = SecondFactor::new(secret);
                            let user = user.clone();
                            done = Some(Page::Phone { user, factor });
                        }
                        Err(error) => self.lock.message = Some(error),
                    }
                }
                if users.len() > 1 {
                    let hint = "Die Sticks dieses Benutzers gelten dann auch nicht mehr.";
                    let remove = Final::RemoveUser(user.clone());
                    self.final_button(ui, "Entfernen", hint, remove);
                }
            });
        }
        if ui.button("+ Benutzer").clicked() {
            done = Some(Page::AddUser);
        }

        ui.separator();
        ui.heading("Sticks");
        ui.label("Ein Stick meldet seinen Benutzer ohne Passwort an. Außerdem lässt sich mit jedem Stick jedes Passwort neu setzen.");
        let plugged = self.lock.sticks.plugged().to_vec();
        for stick in login.sticks() {
            ui.horizontal_wrapped(|ui| {
                ui.label(format!("{} ({})", stick.name, stick.user));
                if plugged
                    .iter()
                    .any(|p| p.keys.iter().any(|key| key.id == stick.id))
                {
                    ui.weak("eingesteckt");
                }
                if stick.is_lost() {
                    ui.colored_label(ui.visuals().warn_fg_color, "verloren, ungültig");
                } else {
                    let hint = "Macht den Stick für immer ungültig. Die anderen Sticks und der Code gelten weiter.";
                    let lost = Final::Lost(stick.id.clone());
                    self.final_button(ui, "Verloren", hint, lost);
                }
            });
        }
        self.new_stick(ui, &plugged);

        ui.separator();
        ui.horizontal(|ui| {
            let hint = "Der alte Code gilt dann nicht mehr.";
            let renew = ui.button("Neuer Wiederherstellungscode");
            if renew.on_hover_text(hint).clicked() {
                let mut login = login.clone();
                match login.renew_code() {
                    Ok(code) => {
                        let user = self.session.lock().user().unwrap_or_default().to_owned();
                        self.show_code(login, code, user);
                    }
                    Err(error) => self.lock.message = Some(error),
                }
            }
            let hint = "OpenLaser lässt sich dann nicht mehr sperren. Alle Benutzer, Sticks und der Code gelten nicht mehr.";
            self.final_button(ui, "Login ganz entfernen", hint, Final::RemoveLogin);
        });
        if let Some(page) = done {
            self.lock.go(page);
        }
    }

    /// Asks once more before it does what cannot be undone.
    fn final_button(&mut self, ui: &mut Ui, text: &str, hint: &str, what: Final) {
        if self.lock.asking.as_ref() != Some(&what) {
            if ui.button(text).on_hover_text(hint).clicked() {
                self.lock.asking = Some(what);
            }
            return;
        }
        let sure = ui.button(format!("{text}: wirklich?")).on_hover_text(hint);
        if ui.button("Doch nicht").clicked() {
            self.lock.asking = None;
        }
        if !sure.clicked() {
            return;
        }
        self.lock.asking = None;
        match what {
            Final::Lost(id) => self.edit_login(|login| {
                login.report_lost(&id);
                Ok(())
            }),
            Final::RemoveUser(user) => {
                self.edit_login(|login| {
                    login.remove_user(&user);
                    Ok(())
                });
                // The new sticks were meant for this one.
                if self.lock.user == user {
                    let login = self.session.lock().login();
                    let first = login.and_then(|l| l.users().next());
                    self.lock.user = first.unwrap_or_default().to_owned();
                }
            }
            Final::NoSecond(user) => self.edit_login(|login| {
                login.set_second(&user, None);
                Ok(())
            }),
            Final::RemoveLogin => {
                self.session.with_lock(|lock| lock.set_login(None));
                self.lock.close();
            }
        }
    }

    fn new_stick(&mut self, ui: &mut Ui, plugged: &[Plugged]) {
        if let Some(result) = self.lock.sticks.written() {
            match result {
                Ok((name, user, key)) => {
                    self.edit_login(|login| login.add_stick(&name, &user, &key));
                    self.lock.stick_name.clear();
                }
                Err(error) => self.lock.message = Some(error),
            }
        }
        ui.strong("Neuer Stick");
        if self.lock.sticks.is_writing() {
            ui.spinner();
            return;
        }
        if plugged.is_empty() {
            ui.weak("USB-Stick einstecken, dann erscheint er hier.");
            return;
        }
        ui.weak(
            "Auf den Stick kommt nur eine kleine Datei. Alles andere darauf bleibt, wie es ist.",
        );
        self.user_choice(ui);
        field(ui, "Name des Sticks", &mut self.lock.stick_name, false);
        for stick in plugged {
            if ui.button(format!("„{}“ einrichten", stick.name)).clicked() {
                let name = match self.lock.stick_name.trim() {
                    "" => stick.name.clone(),
                    name => name.to_owned(),
                };
                let user = self.lock.user.clone();
                self.lock.message = None;
                self.lock.sticks.set_up(name, user, stick.folder.clone());
            }
        }
    }

    /// For a new user, or a new password for the one named.
    fn user_page(&mut self, ui: &mut Ui, existing: Option<String>) {
        match &existing {
            Some(user) => drop(ui.strong(format!("Neues Passwort für {user}"))),
            None => {
                ui.strong("Neuer Benutzer");
                field(ui, "Benutzername", &mut self.lock.user, false);
            }
        }
        let enter = self.lock.password_fields(ui);
        if ui.button("Speichern").clicked() || enter {
            let new = self.lock.new_password().map(str::to_owned);
            let user = self.lock.user.clone();
            self.edit_login(|login| match &existing {
                Some(user) => login.set_password(user, &new?),
                None => login.add_user(&user, &new?),
            });
            if self.lock.message.is_none() {
                self.manage();
            }
        }
        if ui.button("Zurück").clicked() {
            self.manage();
        }
    }

    fn phone_page(&mut self, ui: &mut Ui, user: String, mut factor: SecondFactor) {
        ui.strong(format!("2FA für {user}"));
        ui.label("Mit einer Authenticator-App auf dem Handy scannen, zum Beispiel Google Authenticator. Die Uhrzeit auf Handy und Computer muss stimmen.");
        draw_qr(ui, &factor.address(&user));
        ui.weak(format!("Oder von Hand eintragen: {}", factor.text()));
        let enter = field(
            ui,
            "6-stelliger Code aus der App",
            &mut self.lock.digits,
            false,
        );
        if ui.button("Einschalten").clicked() || enter {
            let digits = std::mem::take(&mut self.lock.digits);
            if factor.accept(&digits, now_s()) {
                self.edit_login(|login| {
                    login.set_second(&user, Some(factor));
                    Ok(())
                });
                return self.manage();
            }
            self.lock.message = Some("Der Code stimmt nicht.".into());
        }
        if ui.button("Zurück").clicked() {
            return self.manage();
        }
        self.lock.page = Page::Phone { user, factor };
    }

    fn manage(&mut self) {
        self.lock.go(Page::Manage);
        self.lock.user = self.session.lock().user().unwrap_or_default().to_owned();
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};

    use core_model::{Command, ShowAction};
    use eframe::egui::{ViewportEvent, ViewportId};
    use egui_kittest::{Harness, kittest::Queryable};

    use super::*;
    use crate::session::Session;
    use crate::timeline::tests::{wait, with_song};
    use crate::ui::tests::{click, harness};

    fn open(library: &Path) -> Harness<'static, App> {
        let mut h = harness();
        // The old one has to let go of the file first.
        h.state_mut().session = Session::unsaved("Test.");
        *h.state_mut() = App::new(Session::open(library));
        h.run_steps(3);
        h
    }

    fn fill(h: &mut Harness<'_, App>, label: &str, text: &str) {
        h.get_by_label(label).focus();
        h.run_steps(2);
        h.get_by_label(label).type_text(text);
        h.run_steps(2);
    }

    fn new_password(h: &mut Harness<'_, App>, password: &str) {
        fill(h, "Neues Passwort", password);
        fill(h, "Passwort wiederholen", password);
    }

    fn log_in(h: &mut Harness<'_, App>, user: &str, password: &str, button: &str) {
        fill(h, "Benutzername", user);
        fill(h, "Passwort", password);
        click(h, button);
    }

    fn locked(h: &Harness<'_, App>) -> bool {
        h.state().session.lock().is_locked()
    }

    fn note_code(h: &mut Harness<'_, App>) -> String {
        let Page::Code { code, .. } = &h.state().lock.page else {
            panic!("no code is shown");
        };
        let code = code.clone();
        click(h, "Fertig");
        assert!(
            matches!(h.state().lock.page, Page::Code { .. }),
            "not noted"
        );
        click(h, "Ich habe den Code aufgeschrieben");
        click(h, "Fertig");
        code
    }

    /// Erika with the password "geheim", through the window. Returns the code.
    fn set_up(h: &mut Harness<'_, App>) -> String {
        click(h, "Sperre");
        fill(h, "Benutzername", "Erika");
        fill(h, "Neues Passwort", "geheim");
        fill(h, "Passwort wiederholen", "geheimer");
        click(h, "Weiter");
        assert!(h.state().lock.message.is_some());
        h.state_mut().lock.repeated.clear();
        fill(h, "Passwort wiederholen", "geheim");
        click(h, "Weiter");
        assert!(h.state().session.lock().login().is_none(), "not yet");
        note_code(h)
    }

    fn lock_it(h: &mut Harness<'_, App>) {
        h.state_mut().lock.close();
        h.run_steps(2);
        click(h, "Sperre");
        click(h, "Jetzt sperren");
        assert!(locked(h));
    }

    #[test]
    fn stays_locked_after_a_restart_until_somebody_logs_in() {
        let dir = tempfile::tempdir().unwrap();
        let library = dir.path().join("library.sqlite");
        let mut h = open(&library);
        assert!(!locked(&h));
        let code = set_up(&mut h);
        assert!(!locked(&h));
        lock_it(&mut h);
        drop(h);

        let mut h = open(&library);
        assert!(locked(&h));
        for gone in [
            "Scharf schalten",
            "Sperre",
            "Library",
            "Tunnel",
            "KI-Zugang",
        ] {
            assert!(h.query_by_label(gone).is_none(), "{gone}");
        }
        log_in(&mut h, "Erika", "falsch", "Entsperren");
        assert!(locked(&h));
        h.state_mut().lock.user.clear();
        log_in(&mut h, "Erika", "geheim", "Entsperren");
        assert!(!locked(&h));
        assert!(h.query_by_label("Scharf schalten").is_some());

        // The password is forgotten.
        lock_it(&mut h);
        click(&mut h, "Passwort vergessen");
        fill(&mut h, "Wiederherstellungscode", "falsch");
        click(&mut h, "Code prüfen");
        assert!(h.query_by_label("Neues Passwort").is_none());
        h.state_mut().lock.code.clear();
        fill(&mut h, "Wiederherstellungscode", &code);
        click(&mut h, "Code prüfen");
        new_password(&mut h, "anders");
        click(&mut h, "Passwort speichern");
        assert!(locked(&h), "the new code comes first");
        assert_ne!(note_code(&mut h), code);
        assert!(!locked(&h));
        drop(h);
        let mut h = open(&library);
        log_in(&mut h, "Erika", "anders", "Entsperren");
        assert!(!locked(&h));

        // And without a login there is no lock.
        click(&mut h, "Sperre");
        click(&mut h, "Benutzer und Sticks");
        log_in(&mut h, "Erika", "anders", "Anmelden");
        click(&mut h, "Login ganz entfernen");
        click(&mut h, "Login ganz entfernen: wirklich?");
        drop(h);
        assert!(!locked(&open(&library)));
    }

    #[test]
    fn show_goes_on_while_only_blackout_is_left() {
        let (mut h, _dir) = with_song();
        let (login, _) = Login::new("Erika", "geheim").unwrap();
        h.state_mut().session.with_lock(|lock| {
            lock.set_login(Some(login));
            lock.unlock("Erika".into());
        });
        let before = h.state().session.project().clone();
        let shape = *before.shapes.keys().next().unwrap();
        h.state_mut().session.toggle_live(shape);
        click(&mut h, "Scharf schalten");
        click(&mut h, "Play");
        lock_it(&mut h);
        let armed = |h: &Harness<'_, App>| h.state().session.control().rig.engine.is_armed();
        assert!(armed(&h));
        assert!(h.state().session.is_live(shape));
        assert_eq!(h.state().player_status().state, DeckState::Playing);

        // As the show thread does for MIDI notes.
        h.state()
            .session
            .control()
            .perform(show_control::Trigger::App, &ShowAction::Pause)
            .unwrap();
        wait(&mut h, |app| app.player_status().state == DeckState::Paused);
        h.state_mut().session.act(&ShowAction::Play);

        h.key_press_modifiers(egui::Modifiers::COMMAND, Key::Z);
        h.run_steps(2);
        assert_eq!(h.state().session.project(), &before);
        for (field, key) in [
            (None, Key::Space),
            (None, Key::Escape),
            (Some("Passwort"), Key::Escape),
        ] {
            h.state().session.control().rig.engine.arm();
            if let Some(field) = field {
                h.get_by_label(field).focus();
                h.run_steps(2);
            }
            h.key_press(key);
            h.run_steps(2);
            assert!(!armed(&h), "{field:?} {key:?}");
        }
        h.state().session.control().rig.engine.arm();
        click(&mut h, "Blackout");
        assert!(!armed(&h));
        assert!(locked(&h));
    }

    #[test]
    fn window_closes_locked_only_without_a_show() {
        let (mut h, _dir) = with_song();
        let (login, _) = Login::new("Erika", "geheim").unwrap();
        h.state_mut().session.with_lock(|lock| {
            lock.set_login(Some(login));
            lock.lock();
        });
        let stays = |h: &mut Harness<'_, App>| {
            let root = h.input_mut().viewports.entry(ViewportId::ROOT).or_default();
            root.events.push(ViewportEvent::Close);
            h.step();
            let output = &h.output().viewport_output[&ViewportId::ROOT];
            output.commands.contains(&ViewportCommand::CancelClose)
        };
        assert!(!stays(&mut h));
        h.state().session.control().rig.engine.arm();
        assert!(stays(&mut h));
        h.state_mut()
            .session
            .with_lock(|lock| lock.unlock("Erika".into()));
        assert!(!stays(&mut h));
    }

    /// Plugs folders in as if they were sticks.
    fn plug_into(h: &mut Harness<'_, App>) -> Arc<Mutex<Vec<(String, PathBuf)>>> {
        let slot: Arc<Mutex<Vec<(String, PathBuf)>>> = Arc::default();
        let drives = slot.clone();
        h.state_mut().lock.sticks =
            Sticks::with(Arc::new(move || Some(drives.lock().unwrap().clone())));
        slot
    }

    #[test]
    fn stick_logs_in_and_resets_any_password_until_it_is_lost() {
        let dir = tempfile::tempdir().unwrap();
        let mut h = open(&dir.path().join("library.sqlite"));
        let slot = plug_into(&mut h);
        let stick = |name: &str| {
            let folder = dir.path().join(name);
            std::fs::create_dir(&folder).unwrap();
            std::fs::write(folder.join("Foto.jpg"), "picture").unwrap();
            (name.to_owned(), folder)
        };
        let (blue, red) = (stick("BLAU"), stick("ROT"));
        let shows = |h: &mut Harness<'_, App>, label: &str| {
            let start = std::time::Instant::now();
            while h.query_by_label(label).is_none() {
                assert!(start.elapsed() < Duration::from_secs(20), "{label}");
                std::thread::sleep(Duration::from_millis(10));
                h.step();
            }
        };
        set_up(&mut h);
        click(&mut h, "+ Benutzer");
        fill(&mut h, "Benutzername", "Max");
        new_password(&mut h, "passwort");
        click(&mut h, "Speichern");

        *slot.lock().unwrap() = vec![blue.clone()];
        shows(&mut h, "„BLAU“ einrichten");
        click(&mut h, "„BLAU“ einrichten");
        shows(&mut h, "BLAU (Erika)");
        *slot.lock().unwrap() = vec![red.clone()];
        shows(&mut h, "„ROT“ einrichten");
        h.state_mut().lock.user = "Max".into();
        fill(&mut h, "Name des Sticks", "Reserve");
        click(&mut h, "„ROT“ einrichten");
        shows(&mut h, "Reserve (Max)");
        for (_, folder) in [&blue, &red] {
            assert_eq!(std::fs::read_dir(folder).unwrap().count(), 2);
            let picture = std::fs::read_to_string(folder.join("Foto.jpg"));
            assert_eq!(picture.unwrap(), "picture");
        }

        lock_it(&mut h);
        shows(&mut h, "Mit Stick anmelden: Reserve");
        assert!(locked(&h), "not by itself");
        click(&mut h, "Mit Stick anmelden: Reserve");
        assert_eq!(h.state().session.lock().user(), Some("Max"));

        // The stick of Max sets the password of Erika.
        lock_it(&mut h);
        click(&mut h, "Passwort vergessen");
        shows(&mut h, "Stick benutzen: Reserve");
        click(&mut h, "Stick benutzen: Reserve");
        h.state_mut().lock.user = "Erika".into();
        new_password(&mut h, "anders");
        click(&mut h, "Passwort speichern");
        assert_eq!(h.state().session.lock().user(), Some("Erika"));

        click(&mut h, "Sperre");
        click(&mut h, "Benutzer und Sticks");
        log_in(&mut h, "Erika", "anders", "Anmelden");
        let id = h.state().session.lock().login().unwrap().sticks()[1]
            .id
            .clone();
        h.state_mut().lock.asking = Some(Final::Lost(id));
        h.run_steps(2);
        click(&mut h, "Verloren: wirklich?");
        shows(&mut h, "verloren, ungültig");
        lock_it(&mut h);
        shows(
            &mut h,
            "Der Stick „Reserve“ ist als verloren gemeldet und gilt nicht mehr.",
        );
        assert!(h.query_by_label("Mit Stick anmelden: Reserve").is_none());
        *slot.lock().unwrap() = vec![blue];
        wait(&mut h, |app| !app.session.lock().is_locked());
        assert_eq!(h.state().session.lock().user(), Some("Erika"));
    }

    /// Long enough for several searches.
    fn let_it_look(h: &mut Harness<'_, App>) {
        for _ in 0..35 {
            std::thread::sleep(Duration::from_millis(100));
            h.step();
        }
    }

    #[test]
    fn stick_logs_in_by_itself_and_asks_before_it_logs_out() {
        let dir = tempfile::tempdir().unwrap();
        let library = dir.path().join("library.sqlite");
        let mut h = open(&library);
        let slot = plug_into(&mut h);
        set_up(&mut h);
        let folder = dir.path().join("BLAU");
        std::fs::create_dir(&folder).unwrap();
        let blue = vec![("BLAU".to_owned(), folder)];
        *slot.lock().unwrap() = blue.clone();
        let_it_look(&mut h);
        click(&mut h, "„BLAU“ einrichten");
        let sticks = |app: &App| app.session.lock().login().unwrap().sticks().len();
        wait(&mut h, |app| sticks(app) == 1);

        // Locked by hand it stays locked, also right after setting up the stick.
        lock_it(&mut h);
        let_it_look(&mut h);
        assert!(locked(&h));
        slot.lock().unwrap().clear();
        let_it_look(&mut h);
        *slot.lock().unwrap() = blue.clone();
        wait(&mut h, |app| !app.session.lock().is_locked());
        assert_eq!(h.state().session.lock().user(), Some("Erika"));

        let question = "Nein, angemeldet bleiben";
        let_it_look(&mut h);
        assert!(h.query_by_label(question).is_none());
        // Pulled out for a moment: the question goes away by itself.
        click(&mut h, "Scharf schalten");
        slot.lock().unwrap().clear();
        wait(&mut h, |app| app.lock.unplugged);
        h.run_steps(2);
        assert!(h.query_by_label(question).is_some());
        *slot.lock().unwrap() = blue.clone();
        wait(&mut h, |app| !app.lock.unplugged);
        h.run_steps(2);
        assert!(h.query_by_label(question).is_none());

        // Without an answer nothing happens, and blackout goes as ever.
        slot.lock().unwrap().clear();
        wait(&mut h, |app| app.lock.unplugged);
        let_it_look(&mut h);
        let armed = |h: &Harness<'_, App>| h.state().session.control().rig.engine.is_armed();
        assert!(!locked(&h) && armed(&h));
        h.key_press(Key::Escape);
        h.run_steps(2);
        assert!(!locked(&h) && !armed(&h));
        assert!(h.query_by_label(question).is_some());
        click(&mut h, "Scharf schalten");
        click(&mut h, "Blackout");
        assert!(!armed(&h));

        // Also in show mode.
        click(&mut h, "Show-Modus");
        click(&mut h, question);
        let_it_look(&mut h);
        assert!(!locked(&h));
        assert!(h.query_by_label(question).is_none());
        h.state_mut().session.set_show_mode(false);
        h.run_steps(2);

        // Yes locks. Plugged in again, it opens.
        lock_it(&mut h);
        let_it_look(&mut h);
        *slot.lock().unwrap() = blue.clone();
        wait(&mut h, |app| !app.session.lock().is_locked());
        slot.lock().unwrap().clear();
        wait(&mut h, |app| app.lock.unplugged);
        h.run_steps(2);
        click(&mut h, "Ja, abmelden");
        assert!(locked(&h));
        let_it_look(&mut h);
        *slot.lock().unwrap() = blue.clone();
        wait(&mut h, |app| !app.session.lock().is_locked());

        // Plugged in already when the program starts.
        drop(h);
        let mut h = open(&library);
        assert!(locked(&h));
        *plug_into(&mut h).lock().unwrap() = blue;
        wait(&mut h, |app| !app.session.lock().is_locked());
        drop(h);

        // After a password no stick is missed.
        let mut h = open(&library);
        let slot = plug_into(&mut h);
        log_in(&mut h, "Erika", "geheim", "Entsperren");
        slot.lock().unwrap().clear();
        let_it_look(&mut h);
        assert!(!locked(&h) && !h.state().lock.unplugged);
    }

    #[test]
    fn forged_stick_does_not_log_in() {
        let dir = tempfile::tempdir().unwrap();
        let mut h = open(&dir.path().join("library.sqlite"));
        let slot = plug_into(&mut h);
        let (mut login, _) = Login::new("Erika", "geheim").unwrap();
        let mut key = crate::login::Key::new().unwrap();
        login.add_stick("BLAU", "Erika", &key).unwrap();
        h.state_mut().session.with_lock(|lock| {
            lock.set_login(Some(login));
            lock.lock();
        });
        key.secret = crate::login::Key::new().unwrap().secret;
        crate::sticks::write_key(dir.path(), &key).unwrap();
        slot.lock()
            .unwrap()
            .push(("BLAU".into(), dir.path().into()));
        wait(&mut h, |app| app.lock.message.is_some());
        let_it_look(&mut h);
        assert!(locked(&h));
    }

    #[test]
    fn phone_is_asked_for_until_it_is_lost() {
        let dir = tempfile::tempdir().unwrap();
        let mut h = open(&dir.path().join("library.sqlite"));
        let code = set_up(&mut h);
        click(&mut h, "2FA einschalten");
        let Page::Phone { factor, .. } = &h.state().lock.page else {
            panic!("no QR code");
        };
        let factor = factor.clone();
        fill(&mut h, "6-stelliger Code aus der App", "12345");
        click(&mut h, "Einschalten");
        assert!(h.state().lock.message.is_some());
        fill(
            &mut h,
            "6-stelliger Code aus der App",
            &factor.digits_at(now_s()),
        );
        click(&mut h, "Einschalten");
        assert!(h.query_by_label("2FA ausschalten").is_some());

        lock_it(&mut h);
        log_in(&mut h, "Erika", "geheim", "Entsperren");
        assert!(locked(&h));
        // Those of the next half minute, because the others are used up.
        h.state_mut().lock.user.clear();
        let label = "Code der Authenticator-App (falls eingerichtet)";
        fill(&mut h, label, &factor.digits_at(now_s() + 30));
        log_in(&mut h, "Erika", "geheim", "Entsperren");
        assert!(!locked(&h));

        lock_it(&mut h);
        click(&mut h, "Passwort vergessen");
        fill(&mut h, "Wiederherstellungscode", &code);
        click(&mut h, "Code prüfen");
        new_password(&mut h, "anders");
        click(&mut h, "2FA ausschalten, das Handy ist auch weg");
        click(&mut h, "Passwort speichern");
        note_code(&mut h);
        lock_it(&mut h);
        log_in(&mut h, "Erika", "anders", "Entsperren");
        assert!(!locked(&h));
    }

    #[test]
    fn neither_undo_nor_a_backup_changes_the_login() {
        let dir = tempfile::tempdir().unwrap();
        let mut h = open(&dir.path().join("library.sqlite"));
        set_up(&mut h);
        let login = h.state().session.lock().login().cloned();
        let session = &mut h.state_mut().session;
        session.add_interface();
        session.undo();
        session.undo();
        let empty = core_model::Project::default();
        let restore: Command = session.project().replaced_by(empty);
        session.execute(restore);
        assert!(session.project().shapes.is_empty());
        assert_eq!(session.lock().login().cloned(), login);
    }

    /// `OPENLASER_SCREENSHOT=out cargo test -p app-ui lock_pictures -- --ignored`
    #[test]
    #[ignore = "needs a graphics driver"]
    fn lock_pictures() {
        let out = std::env::var("OPENLASER_SCREENSHOT").expect("OPENLASER_SCREENSHOT is set");
        let out = PathBuf::from(out);
        let dir = tempfile::tempdir().unwrap();
        let app = App::new(Session::open(&dir.path().join("library.sqlite")));
        let mut h = Harness::builder()
            .with_size(Vec2::new(1280.0, 800.0))
            .with_pixels_per_point(2.0)
            .wgpu()
            .build_ui_state(|ui, app: &mut App| app.frame(ui), app);
        let slot = plug_into(&mut h);
        let save = |h: &mut Harness<'_, App>, name: &str| {
            for _ in 0..30 {
                std::thread::sleep(Duration::from_millis(50));
                h.step();
            }
            h.render().unwrap().save(out.join(name)).unwrap();
        };
        click(&mut h, "Sperre");
        save(&mut h, "1-einrichten.png");
        fill(&mut h, "Benutzername", "Erika");
        new_password(&mut h, "geheim");
        click(&mut h, "Weiter");
        save(&mut h, "2-code.png");
        note_code(&mut h);
        let folder = dir.path().join("BLAU");
        std::fs::create_dir(&folder).unwrap();
        slot.lock().unwrap().push(("BLAU".into(), folder));
        save(&mut h, "3-verwalten.png");
        click(&mut h, "„BLAU“ einrichten");
        save(&mut h, "4-stick.png");
        click(&mut h, "2FA einschalten");
        save(&mut h, "5-2fa.png");
        h.state_mut().lock.close();
        let login = h.state().session.lock().login().unwrap();
        let id = login.sticks()[0].id.clone();
        h.state_mut().lock.logged_in_with = Some(id);
        slot.lock().unwrap().clear();
        save(&mut h, "8-ausgesteckt.png");
        lock_it(&mut h);
        save(&mut h, "6-gesperrt.png");
        click(&mut h, "Passwort vergessen");
        save(&mut h, "7-vergessen.png");
    }
}
