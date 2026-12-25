//! A username with its password, and memory that is overwritten before it is released.
//!
//! This covers every copy that Companion makes itself. Copies inside the WebView, D-Bus and
//! the operating system are out of its reach.

use std::fmt;
use std::ops::{Deref, DerefMut};
use std::sync::atomic::{Ordering, compiler_fence};

const REDACTED: &str = "[redacted]";

/// Something whose memory can be overwritten.
pub trait Wipe {
    fn wipe(&mut self);
}

impl Wipe for Vec<u8> {
    /// Includes the unused capacity, where earlier contents may remain.
    fn wipe(&mut self) {
        let (start, capacity) = (self.as_mut_ptr(), self.capacity());
        for offset in 0..capacity {
            // SAFETY: the whole capacity belongs to this vector. Volatile writes can't be
            // left out, although nobody reads the memory again.
            unsafe { start.add(offset).write_volatile(0) };
        }
        compiler_fence(Ordering::SeqCst);
    }
}

impl Wipe for String {
    fn wipe(&mut self) {
        // Doesn't copy.
        std::mem::take(self).into_bytes().wipe();
    }
}

/// Overwrites its value when it is dropped.
///
/// A value that grows beyond its capacity leaves a copy behind, so the capacity has to be
/// reserved before anything secret is added.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Wiped<T: Wipe>(T);

impl<T: Wipe> Wiped<T> {
    pub fn new(value: T) -> Self {
        Self(value)
    }
}

impl<T: Wipe> Deref for Wiped<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T: Wipe> DerefMut for Wiped<T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.0
    }
}

impl<T: Wipe> Drop for Wiped<T> {
    fn drop(&mut self) {
        self.0.wipe();
    }
}

impl<T: Wipe> fmt::Debug for Wiped<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(REDACTED)
    }
}

/// What a user signs in with. `Debug` doesn't show it.
#[derive(Clone, PartialEq, Eq)]
pub struct Credentials {
    username: Wiped<String>,
    password: Wiped<String>,
}

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Credentials({REDACTED})")
    }
}

impl Credentials {
    pub fn new(username: impl Into<String>, password: impl Into<String>) -> Self {
        Self {
            username: Wiped::new(username.into()),
            password: Wiped::new(password.into()),
        }
    }

    /// Reads the fields of a submitted login form.
    pub fn from_fields<K: AsRef<str>, V: Into<String>>(
        fields: impl IntoIterator<Item = (K, V)>,
    ) -> Option<Self> {
        let (mut username, mut password) = (None, None);
        for (name, value) in fields {
            let value = Wiped::new(value.into());
            match name.as_ref() {
                "username" => username = Some(value),
                "password" => password = Some(value),
                _ => {}
            }
        }
        Some(Self {
            username: username?,
            password: password?,
        })
    }

    pub fn username(&self) -> &str {
        &self.username
    }

    pub fn password(&self) -> &str {
        &self.password
    }

    /// Whether the server treats both the same. It ignores the case of a username and the
    /// space around it.
    pub fn same_login(&self, other: &Self) -> bool {
        let normalized = |it: &Self| Wiped::new(it.username.trim().to_lowercase());
        self.password == other.password && normalized(self) == normalized(other)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wiping_overwrites_the_whole_allocation() {
        let mut bytes = Vec::with_capacity(32);
        bytes.extend_from_slice(b"username and password");
        bytes.truncate(8);
        bytes.wipe();
        // SAFETY: `wipe` has initialised the whole capacity.
        unsafe { bytes.set_len(bytes.capacity()) };
        assert!(bytes.len() >= 32 && bytes.iter().all(|byte| *byte == 0));

        let mut text = String::from("password");
        text.wipe();
        assert!(text.is_empty());
    }

    #[test]
    fn a_dropped_value_is_wiped() {
        use std::cell::Cell;
        use std::rc::Rc;

        struct Probe(Rc<Cell<u32>>);
        impl Wipe for Probe {
            fn wipe(&mut self) {
                self.0.set(self.0.get() + 1);
            }
        }
        let wiped = Rc::new(Cell::new(0));
        let mut value = Some(Wiped::new(Probe(wiped.clone())));
        assert_eq!(wiped.get(), 0);
        value.replace(Wiped::new(Probe(wiped.clone())));
        assert_eq!(wiped.get(), 1, "replaced");
        drop(value);
        assert_eq!(wiped.get(), 2, "dropped");
    }

    #[test]
    fn only_complete_login_fields_are_read() {
        let fields = [("_csrf", "x"), ("username", "a"), ("password", "b"), ("next", "/")];
        let credentials = Credentials::from_fields(fields).unwrap();
        assert_eq!((credentials.username(), credentials.password()), ("a", "b"));
        assert_eq!(Credentials::from_fields([("username", "a")]), None);
        assert_eq!(Credentials::from_fields([("password", "a")]), None);
    }

    #[test]
    fn nothing_shows_them() {
        let credentials = Credentials::new("someone", "secret");
        for text in [
            format!("{credentials:?}"),
            format!("{:#?}", Some(&credentials)),
            format!("{:?}", Wiped::new(String::from("someone secret"))),
            format!("{:?}", Wiped::new(b"someone secret".to_vec())),
        ] {
            assert!(!text.contains("someone") && !text.contains("secret"), "{text}");
            assert!(text.contains(REDACTED));
        }
    }

    #[test]
    fn logins_are_compared_as_the_server_does() {
        let saved = Credentials::new("Someone", "pass");
        assert!(saved.same_login(&Credentials::new(" someone ", "pass")));
        assert!(!saved.same_login(&Credentials::new("someone", "Pass")));
        assert!(!saved.same_login(&Credentials::new("someone", "pass ")));
        assert!(!saved.same_login(&Credentials::new("other", "pass")));
    }
}
