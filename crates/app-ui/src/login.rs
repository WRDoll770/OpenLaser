//! The login that locks the program: who gets in, and how to get back in without
//! the password. Only hashes are kept, never the password, the code or the keys.

use std::time::{Duration, Instant};

use crate::second_factor::SecondFactor;
use argon2::Argon2;
use argon2::password_hash::phc::PasswordHash;
use argon2::password_hash::{PasswordHasher, PasswordVerifier};
use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;

pub const MIN_PASSWORD: usize = 6;
/// So many mistakes are free.
const FREE_FAILURES: u32 = 2;
const FIRST_WAIT: Duration = Duration::from_secs(30);
const LONGEST_WAIT: Duration = Duration::from_secs(300);

/// Without letters that look like digits, and without U (Crockford's base 32).
const LETTERS: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const CODE_LENGTH: usize = 20;

/// What a recovery stick carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Key {
    /// Tells the sticks apart, not secret.
    pub id: String,
    pub secret: String,
}

impl Key {
    pub fn new() -> Result<Self, String> {
        let hex = |bytes: &[u8]| bytes.iter().map(|b| format!("{b:02x}")).collect();
        Ok(Self {
            id: hex(&random::<8>()?),
            secret: hex(&random::<32>()?),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct User {
    name: String,
    password: String,
    /// Asked for with the password. Sticks and the code do without it.
    second: Option<SecondFactor>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Stick {
    pub id: String,
    pub name: String,
    /// Whom it logs in.
    pub user: String,
    /// `None` once it has been reported lost, which cannot be taken back.
    hash: Option<String>,
}

impl Stick {
    pub fn is_lost(&self) -> bool {
        self.hash.is_none()
    }
}

/// Everybody who may unlock the program. All of them may do the same.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Login {
    /// Never empty.
    users: Vec<User>,
    code: String,
    sticks: Vec<Stick>,
    /// Wrong passwords and wrong codes. Kept, so that a restart does not give new
    /// attempts.
    failures: [u32; 2],
}

impl Login {
    /// Also returns the recovery code, which is not kept anywhere.
    pub fn new(user: &str, password: &str) -> Result<(Self, String), String> {
        let mut login = Self {
            users: Vec::new(),
            code: String::new(),
            sticks: Vec::new(),
            failures: [0; 2],
        };
        login.add_user(user, password)?;
        let code = login.renew_code()?;
        Ok((login, code))
    }

    /// Makes a new recovery code and with it the old one void.
    pub fn renew_code(&mut self) -> Result<String, String> {
        let letters = random::<CODE_LENGTH>()?.map(|b| char::from(LETTERS[usize::from(b % 32)]));
        self.code = hash(&String::from_iter(letters))?;
        let groups: Vec<_> = letters.chunks(5).map(String::from_iter).collect();
        Ok(groups.join("-"))
    }

    pub fn users(&self) -> impl Iterator<Item = &str> {
        self.users.iter().map(|u| u.name.as_str())
    }

    pub fn sticks(&self) -> &[Stick] {
        &self.sticks
    }

    fn position(&self, user: &str) -> Option<usize> {
        let user = same_name(user);
        self.users.iter().position(|u| same_name(&u.name) == user)
    }

    pub fn add_user(&mut self, user: &str, password: &str) -> Result<(), String> {
        if user.trim().is_empty() {
            return Err("Der Benutzername fehlt.".into());
        }
        if self.position(user).is_some() {
            return Err("Diesen Benutzer gibt es schon.".into());
        }
        self.users.push(User {
            name: user.trim().to_owned(),
            password: password_hash(password)?,
            second: None,
        });
        Ok(())
    }

    pub fn set_password(&mut self, user: &str, password: &str) -> Result<(), String> {
        let position = self.position(user);
        let position = position.ok_or("Diesen Benutzer gibt es nicht mehr.")?;
        self.users[position].password = password_hash(password)?;
        Ok(())
    }

    pub fn has_second(&self, user: &str) -> bool {
        let position = self.position(user);
        position.is_some_and(|p| self.users[p].second.is_some())
    }

    /// Switches the second factor on or off.
    pub fn set_second(&mut self, user: &str, second: Option<SecondFactor>) {
        if let Some(position) = self.position(user) {
            self.users[position].second = second;
        }
    }

    /// With the sticks. The last user stays, otherwise nobody could unlock.
    pub fn remove_user(&mut self, user: &str) {
        if self.users.len() > 1 {
            self.users.retain(|u| u.name != user);
            self.sticks.retain(|s| s.user != user);
        }
    }

    pub fn add_stick(&mut self, name: &str, user: &str, key: &Key) -> Result<(), String> {
        let position = self.position(user);
        let position = position.ok_or("Diesen Benutzer gibt es nicht mehr.")?;
        self.sticks.push(Stick {
            id: key.id.clone(),
            name: name.trim().to_owned(),
            user: self.users[position].name.clone(),
            hash: Some(hash(&key.secret)?),
        });
        Ok(())
    }

    /// Its key never works again. All other sticks and the code still do.
    pub fn report_lost(&mut self, id: &str) {
        for stick in self.sticks.iter_mut().filter(|s| s.id == id) {
            stick.hash = None;
        }
    }

    /// The registered stick that one of the keys names, if possible one that is not
    /// lost. Whether the key is genuine only [`Self::check_keys`] knows.
    pub fn stick_of(&self, keys: &[Key]) -> Option<&Stick> {
        let known = |stick: &&Stick| keys.iter().any(|key| key.id == stick.id);
        let sticks = self.sticks.iter().filter(known);
        sticks.min_by_key(|stick| stick.is_lost())
    }

    /// Whom the stick with these keys logs in. Its secrets are far too long for
    /// guessing, so mistakes cost no time.
    pub fn check_keys(&self, keys: &[Key]) -> Result<String, String> {
        let fits = |stick: &&Stick| {
            stick.hash.as_ref().is_some_and(|hash| {
                let mut keys = keys.iter().filter(|key| key.id == stick.id);
                keys.any(|key| matches(&key.secret, hash))
            })
        };
        if let Some(stick) = self.sticks.iter().find(fits) {
            return Ok(stick.user.clone());
        }
        Err(match self.stick_of(keys) {
            Some(stick) if stick.is_lost() => {
                "Dieser Stick wurde als verloren gemeldet und gilt nicht mehr."
            }
            Some(_) => "Der Schlüssel auf dem Stick stimmt nicht.",
            None => "Dieser Stick wurde hier nicht eingerichtet.",
        }
        .into())
    }
}

fn password_hash(password: &str) -> Result<String, String> {
    if password.chars().count() < MIN_PASSWORD {
        return Err(format!(
            "Das Passwort braucht mindestens {MIN_PASSWORD} Zeichen."
        ));
    }
    hash(&composed(password))
}

fn same_name(user: &str) -> String {
    composed(user.trim()).to_lowercase()
}

pub fn random<const N: usize>() -> Result<[u8; N], String> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(|e| format!("Keine Zufallszahlen: {e}"))?;
    Ok(bytes)
}

fn hash(secret: &str) -> Result<String, String> {
    let hash: PasswordHash = Argon2::default()
        .hash_password(secret.as_bytes())
        .map_err(|e| e.to_string())?;
    Ok(hash.to_string())
}

fn matches(secret: &str, hash: &str) -> bool {
    PasswordHash::new(hash).is_ok_and(|hash| {
        let argon2 = Argon2::default();
        argon2.verify_password(secret.as_bytes(), &hash).is_ok()
    })
}

/// Keyboards and systems differ in how they put an umlaut together.
fn composed(text: &str) -> String {
    text.nfc().collect()
}

/// Forgives what goes wrong when copying from paper.
fn read_code(typed: &str) -> String {
    let letters = typed.chars().filter(char::is_ascii_alphanumeric);
    let letters = letters.map(|c| match c.to_ascii_uppercase() {
        'O' => '0',
        'I' | 'L' => '1',
        c => c,
    });
    letters.collect()
}

/// What can be guessed. Mistakes are counted apart, so that nobody can block the
/// recovery by typing wrong passwords.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Way {
    Password,
    Code,
}

fn wait_after(failures: u32) -> Option<Duration> {
    let doublings = failures.checked_sub(FREE_FAILURES + 1)?;
    let factor = 1u32.checked_shl(doublings).unwrap_or(u32::MAX);
    Some(FIRST_WAIT.saturating_mul(factor).min(LONGEST_WAIT))
}

#[derive(Default)]
pub struct Lock {
    login: Option<Login>,
    locked: bool,
    /// Who unlocked it.
    user: Option<String>,
    /// Until when nothing is accepted, for each [`Way`].
    waits: [Option<Instant>; 2],
}

impl Lock {
    /// As after a start: locked if there is a login. Waiting times begin again,
    /// so a restart never shortens them.
    pub fn new(login: Option<Login>) -> Self {
        let wait = |failures| Some(Instant::now() + wait_after(failures)?);
        Self {
            locked: login.is_some(),
            user: None,
            waits: login.as_ref().map_or([None; 2], |l| l.failures.map(wait)),
            login,
        }
    }

    pub fn login(&self) -> Option<&Login> {
        self.login.as_ref()
    }

    pub fn is_locked(&self) -> bool {
        self.locked
    }

    pub fn user(&self) -> Option<&str> {
        self.user.as_deref()
    }

    /// Without a login nobody could unlock it again.
    pub fn lock(&mut self) {
        self.locked = self.login.is_some();
        self.user = None;
    }

    /// Only after a check, or for whoever has just set up the login.
    pub fn unlock(&mut self, user: String) {
        self.locked = false;
        self.user = Some(user);
    }

    /// The new state counts at once. Mistakes made before are forgotten.
    pub fn set_login(&mut self, login: Option<Login>) {
        self.waits = [None; 2];
        if login.is_none() {
            self.locked = false;
            self.user = None;
        }
        self.login = login.map(|login| Login {
            failures: [0; 2],
            ..login
        });
    }

    /// The name of the user as it was set up. Password and digits are one attempt,
    /// so that a known password does not give endless guesses at the digits.
    pub fn check_password(
        &mut self,
        user: &str,
        password: &str,
        digits: &str,
        now_s: u64,
    ) -> Result<String, String> {
        let second = |login: &Login| login.users.iter().any(|u| u.second.is_some());
        let wrong = match self.login.as_ref().is_some_and(second) {
            true => "Benutzername, Passwort oder Code der Authenticator-App stimmt nicht.",
            false => "Benutzername oder Passwort stimmt nicht.",
        };
        self.attempt(Way::Password, wrong, |login| {
            let position = login.position(user);
            // Also without such a user, so that the time does not give that away.
            let known = login.users.get_mut(position.unwrap_or(0))?;
            let right = matches(&composed(password), &known.password) && position.is_some();
            let second = known.second.as_mut();
            // Digits are only used up together with the right password.
            let right = right && second.is_none_or(|second| second.accept(digits, now_s));
            right.then(|| known.name.clone())
        })
    }

    pub fn check_code(&mut self, code: &str) -> Result<(), String> {
        self.attempt(Way::Code, "Der Code stimmt nicht.", |login| {
            matches(&read_code(code), &login.code).then_some(())
        })
    }

    /// Time left until the next attempt is allowed.
    pub fn wait(&self, way: Way) -> Option<Duration> {
        let left = self.waits[way as usize]?.saturating_duration_since(Instant::now());
        (!left.is_zero()).then_some(left)
    }

    fn attempt<T>(
        &mut self,
        way: Way,
        wrong: &str,
        check: impl FnOnce(&mut Login) -> Option<T>,
    ) -> Result<T, String> {
        if self.wait(way).is_some() {
            return Err("Bitte die Wartezeit abwarten.".into());
        }
        let login = self.login.as_mut().ok_or("Es gibt keinen Login.")?;
        let result = check(login);
        let failures = &mut login.failures[way as usize];
        *failures = match result {
            Some(_) => 0,
            None => failures.saturating_add(1),
        };
        self.waits[way as usize] = wait_after(*failures).map(|wait| Instant::now() + wait);
        result.ok_or_else(|| wrong.into())
    }

    #[cfg(test)]
    pub fn end_waits(&mut self) {
        self.waits = [None; 2];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lock() -> (Lock, String) {
        let (login, code) = Login::new(" Erika ", "geheim ü").unwrap();
        (Lock::new(Some(login)), code)
    }

    #[test]
    fn only_the_right_name_and_password_count() {
        let (mut lock, _) = lock();
        assert!(lock.is_locked(), "as after every start");
        for (user, password) in [("Erika", "Geheim ü"), ("Eva", "geheim ü")] {
            assert!(lock.check_password(user, password, "", 0).is_err());
        }
        // The umlaut put together from two characters.
        let user = lock
            .check_password("erika", "geheim u\u{308}", "", 0)
            .unwrap();
        lock.unlock(user);
        assert_eq!((lock.is_locked(), lock.user()), (false, Some("Erika")));
        lock.lock();
        assert_eq!((lock.is_locked(), lock.user()), (true, None));

        let mut none = Lock::new(None);
        none.lock();
        assert!(!none.is_locked());
        assert!(none.check_password("", "", "", 0).is_err());
        assert!(Login::new(" ", "geheim").is_err());
        assert!(Login::new("Erika", "kurz").is_err());
    }

    #[test]
    fn every_user_has_a_password_of_their_own() {
        let mut login = Login::new("Erika", "geheim").unwrap().0;
        login.add_user("Max", "passwort").unwrap();
        assert!(login.add_user("max ", "passwort").is_err());
        let mut lock = Lock::new(Some(login.clone()));
        assert_eq!(
            lock.check_password("Max", "passwort", "", 0).unwrap(),
            "Max"
        );
        assert!(lock.check_password("Max", "geheim", "", 0).is_err());

        let key = Key::new().unwrap();
        login.add_stick("Blau", "Max", &key).unwrap();
        login.remove_user("Max");
        assert!(login.check_keys(&[key]).is_err());
        login.remove_user("Erika");
        assert_eq!(login.users().collect::<Vec<_>>(), ["Erika"]);
    }

    #[test]
    fn second_factor_is_asked_of_its_user_only() {
        let now = 1_800_000_000;
        let factor = SecondFactor::new([7; 20]);
        let (mut login, code) = Login::new("Erika", "geheim").unwrap();
        login.add_user("Max", "passwort").unwrap();
        login.set_second("Erika", Some(factor.clone()));
        let key = Key::new().unwrap();
        login.add_stick("Blau", "Erika", &key).unwrap();
        assert_eq!(login.check_keys(&[key]).unwrap(), "Erika");
        let mut lock = Lock::new(Some(login));
        lock.check_password("Max", "passwort", "", now).unwrap();
        let digits = factor.digits_at(now);
        assert!(lock.check_password("Erika", "geheim", "", now).is_err());
        assert!(
            lock.check_password("Erika", "falsch", &digits, now)
                .is_err()
        );
        lock.check_password("Erika", "geheim", &digits, now)
            .unwrap();
        assert!(
            lock.check_password("Erika", "geheim", &digits, now)
                .is_err()
        );
        lock.check_code(&code).unwrap();

        // The right password alone does not give new guesses.
        lock.end_waits();
        for _ in 0..3 {
            let _ = lock.check_password("Erika", "geheim", "000000", now);
        }
        assert!(lock.wait(Way::Password).is_some());
    }

    #[test]
    fn mistakes_cost_time_even_after_a_restart() {
        let (mut lock, code) = lock();
        for _ in 0..3 {
            assert_eq!(lock.wait(Way::Password), None);
            assert!(lock.check_password("Erika", "falsch", "", 0).is_err());
        }
        assert!(lock.check_password("Erika", "geheim ü", "", 0).is_err());
        let saved = serde_json::to_string(lock.login().unwrap()).unwrap();
        for secret in ["geheim", &code, &code.replace('-', "")] {
            assert!(!saved.contains(secret));
        }
        let mut lock = Lock::new(Some(serde_json::from_str(&saved).unwrap()));
        assert!(lock.wait(Way::Password).unwrap() > FIRST_WAIT / 2);
        assert!(lock.check_password("Erika", "geheim ü", "", 0).is_err());
        assert_eq!(lock.check_code(&code), Ok(()), "is not held up by that");
        lock.end_waits();
        lock.check_password("Erika", "geheim ü", "", 0).unwrap();
        assert!(lock.check_password("Erika", "falsch", "", 0).is_err());
        assert_eq!(
            lock.wait(Way::Password),
            None,
            "counts from the start again"
        );

        let seconds = |n| wait_after(n).map(|w| w.as_secs());
        let waits = [2, 3, 4, 5, 6, 7, 40, u32::MAX].map(seconds);
        assert_eq!(waits[..4], [None, Some(30), Some(60), Some(120)]);
        assert_eq!(waits[4..], [Some(240), Some(300), Some(300), Some(300)]);
    }

    #[test]
    fn code_works_as_copied_from_paper_until_there_is_a_new_one() {
        let (mut lock, code) = lock();
        assert_eq!(code.len(), 23);
        assert!(lock.check_code("").is_err());
        let sloppy = code.to_lowercase().replace('-', " ");
        let sloppy = sloppy.replace('0', "o").replace('1', "l");
        lock.check_code(&sloppy).unwrap();
        assert!(lock.is_locked(), "a new password comes first");
        let mut login = lock.login().unwrap().clone();
        login.set_password("Erika", "anders").unwrap();
        let new_code = login.renew_code().unwrap();
        lock.set_login(Some(login));
        assert!(lock.check_code(&code).is_err());
        lock.check_code(&new_code).unwrap();
        assert!(lock.check_password("Erika", "geheim ü", "", 0).is_err());
        lock.check_password("Erika", "anders", "", 0).unwrap();
    }

    #[test]
    fn lost_stick_is_void_and_the_others_are_not() {
        let (mut login, code) = Login::new("Erika", "geheim").unwrap();
        login.add_user("Max", "passwort").unwrap();
        let (a, b) = (Key::new().unwrap(), Key::new().unwrap());
        let one = std::slice::from_ref;
        assert!(login.check_keys(one(&a)).is_err());
        login.add_stick("A", "Erika", &a).unwrap();
        login.add_stick("B", "Max", &b).unwrap();
        let forged = Key {
            id: a.id.clone(),
            secret: b.secret.clone(),
        };
        assert!(login.check_keys(&[forged]).is_err());
        assert_eq!(login.check_keys(one(&a)).unwrap(), "Erika");

        login.report_lost(&a.id);
        let error = login.check_keys(one(&a)).unwrap_err();
        assert!(error.contains("verloren"));
        assert_eq!(login.check_keys(one(&b)).unwrap(), "Max");
        // Stays so with a new password and after a restart.
        login.set_password("Erika", "anders").unwrap();
        let saved = serde_json::to_string(&login).unwrap();
        assert!(!saved.contains(&b.secret));
        let mut login: Login = serde_json::from_str(&saved).unwrap();
        assert!(login.check_keys(one(&a)).is_err());
        login.check_keys(one(&b)).unwrap();
        // The same stick, set up once more.
        let again = Key::new().unwrap();
        login.add_stick("A", "Erika", &again).unwrap();
        let both = [a, again];
        assert!(!login.stick_of(&both).unwrap().is_lost());
        login.check_keys(&both).unwrap();
        Lock::new(Some(login)).check_code(&code).unwrap();
    }
}
