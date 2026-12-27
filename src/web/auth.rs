//! Signing in: the password, the sessions it opens, and slowing down
//! guesses.

use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use argon2::Argon2;
use argon2::password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash};
use kru::Store;
use kru::config::Config;
use serde::{Deserialize, Serialize};

/// Shortest password accepted.
const MIN_LENGTH: usize = 8;

/// A browser is signed out after this long without a visit.
pub const SESSION_IDLE: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// Private buckets lock again after this long without a request. An open,
/// visible page keeps asking for changes, so this starts when it's left.
const UNLOCKED_IDLE: Duration = Duration::from_secs(15 * 60);

/// Wrong passwords allowed before sign-in starts to pause.
const FREE_ATTEMPTS: u32 = 5;

/// Longest pause after a wrong password.
const MAX_PAUSE: Duration = Duration::from_secs(5 * 60);

/// The sign-in password, as an Argon2id hash. It's kept in `web.json` next
/// to the config file: outside the store, so it is never synced.
#[derive(Serialize, Deserialize)]
pub struct Password {
    password_hash: String,
}

impl Password {
    fn path() -> Result<PathBuf> {
        Ok(Config::path()?.with_file_name("web.json"))
    }

    /// The saved password, if one was chosen.
    pub fn load() -> Result<Option<Password>> {
        let path = Password::path()?;
        if !path.exists() {
            return Ok(None);
        }
        let text = fs::read_to_string(&path).with_context(|| path.display().to_string())?;
        let password: Password = serde_json::from_str(&text)
            .with_context(|| format!("{} isn't valid", path.display()))?;
        Ok(Some(password))
    }

    /// Hashes `password` and saves it, readable only by this user.
    pub fn save(password: &str) -> Result<Password> {
        let password = Password::new(password)?;
        let path = Password::path()?;
        if let Some(folder) = path.parent() {
            fs::create_dir_all(folder)?;
        }
        // Written anew, so an old file's permissions don't carry over.
        let temporary = path.with_extension("json.tmp");
        let _ = fs::remove_file(&temporary);
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        options
            .open(&temporary)
            .and_then(|mut file| file.write_all(serde_json::to_string(&password)?.as_bytes()))
            .and_then(|()| fs::rename(&temporary, &path))
            .with_context(|| format!("couldn't write {}", path.display()))?;
        Ok(password)
    }

    pub fn new(password: &str) -> Result<Password> {
        if password.chars().count() < MIN_LENGTH {
            bail!("the password needs at least {MIN_LENGTH} characters");
        }
        let hash = Argon2::default()
            .hash_password(password.as_bytes())
            .map_err(|err| anyhow!("couldn't hash the password: {err}"))?;
        Ok(Password {
            password_hash: hash.to_string(),
        })
    }

    fn matches(&self, password: &str) -> bool {
        PasswordHash::new(&self.password_hash).is_ok_and(|hash| {
            Argon2::default()
                .verify_password(password.as_bytes(), &hash)
                .is_ok()
        })
    }
}

/// The store with a browser's private buckets unlocked, if they are. Other
/// browsers don't see them.
pub type Unlocked = Option<Store>;

/// One signed-in browser.
pub struct Session {
    last_seen: Instant,
    pub unlocked: Unlocked,
}

/// Who is signed in, and how sign-in attempts are going.
pub struct Auth {
    password: Password,
    sessions: HashMap<String, Session>,
    failures: u32,
    paused_until: Option<Instant>,
}

/// Why signing in failed.
#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    WrongPassword,
    /// Too many wrong passwords; try again after this long.
    Paused(Duration),
}

impl Auth {
    pub fn new(password: Password) -> Auth {
        Auth {
            password,
            sessions: HashMap::new(),
            failures: 0,
            paused_until: None,
        }
    }

    /// Opens a session if `password` is right, and returns its token.
    pub fn sign_in(&mut self, password: &str) -> Result<std::result::Result<String, Refused>> {
        let now = Instant::now();
        if let Some(until) = self.paused_until.filter(|until| *until > now) {
            return Ok(Err(Refused::Paused(until - now)));
        }
        if !self.password.matches(password) {
            self.failures += 1;
            if let Some(over) = self.failures.checked_sub(FREE_ATTEMPTS) {
                let pause = Duration::from_secs(1 << over.min(10)).min(MAX_PAUSE);
                self.paused_until = Some(Instant::now() + pause);
            }
            return Ok(Err(Refused::WrongPassword));
        }
        self.failures = 0;
        self.paused_until = None;

        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).map_err(|err| anyhow!("no randomness: {err}"))?;
        let token: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        let session = Session {
            last_seen: now,
            unlocked: None,
        };
        self.sessions.insert(token.clone(), session);
        Ok(Ok(token))
    }

    pub fn sign_out(&mut self, token: &str) {
        self.sessions.remove(token);
    }

    /// The session for `token`, if it's signed in. Counts as a visit.
    pub fn session(&mut self, token: &str) -> Option<&mut Session> {
        self.expire();
        let session = self.sessions.get_mut(token)?;
        session.last_seen = Instant::now();
        Some(session)
    }

    /// Signs out idle browsers, and locks private buckets nobody is looking
    /// at.
    pub fn expire(&mut self) {
        self.sessions
            .retain(|_, session| session.last_seen.elapsed() < SESSION_IDLE);
        for session in self.sessions.values_mut() {
            if session.last_seen.elapsed() >= UNLOCKED_IDLE {
                session.unlocked = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_right_password_signs_in() {
        assert!(Password::new("short").is_err());
        let mut auth = Auth::new(Password::new("correct horse").unwrap());
        assert_eq!(auth.sign_in("wrong").unwrap(), Err(Refused::WrongPassword));
        let token = auth.sign_in("correct horse").unwrap().unwrap();
        assert!(auth.session(&token).is_some());
        assert!(auth.session("").is_none());
        auth.sign_out(&token);
        assert!(auth.session(&token).is_none());
    }

    #[test]
    fn guessing_pauses_sign_in_even_for_the_right_password() {
        let mut auth = Auth::new(Password::new("correct horse").unwrap());
        for _ in 0..FREE_ATTEMPTS {
            auth.failures += 1;
        }
        assert_eq!(auth.sign_in("wrong").unwrap(), Err(Refused::WrongPassword));
        assert!(matches!(
            auth.sign_in("correct horse").unwrap(),
            Err(Refused::Paused(_))
        ));
        auth.paused_until = None;
        assert!(auth.sign_in("correct horse").unwrap().is_ok());
    }

    #[test]
    fn idle_sessions_lock_and_then_expire() {
        let Some(earlier) = Instant::now().checked_sub(UNLOCKED_IDLE) else {
            return; // The computer started less than 15 minutes ago.
        };
        let dir = std::env::temp_dir().join(format!("kru-auth-{}", uuid::Uuid::new_v4()));
        let mut auth = Auth::new(Password::new("correct horse").unwrap());
        let token = auth.sign_in("correct horse").unwrap().unwrap();
        let session = auth.session(&token).unwrap();
        session.unlocked = Some(Store::open(&dir).unwrap());
        assert!(auth.session(&token).unwrap().unlocked.is_some());
        auth.session(&token).unwrap().last_seen = earlier;
        assert!(auth.session(&token).unwrap().unlocked.is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
