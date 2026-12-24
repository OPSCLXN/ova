//! Panics that end nothing.
//!
//! Pictures, sounds and films are made by others, and read by a great deal of code that
//! others wrote: some file, some day, will make some of it panic. That must be no more
//! than a file that cannot be read. Anything else that panics is a defect of ours, of
//! which nothing is known: then the program ends.

use std::cell::Cell;
use std::panic::{catch_unwind, AssertUnwindSafe};

thread_local! {
    /// How many times within [`contain`] this thread is.
    static CONTAINED: Cell<u32> = const { Cell::new(0) };
}

/// Do something that may panic because of what it is given.
///
/// # Errors
/// If it did, with what it said. What it was working on must then be thrown away.
pub fn contain<T>(work: impl FnOnce() -> T) -> Result<T, String> {
    CONTAINED.set(CONTAINED.get() + 1);
    let result = catch_unwind(AssertUnwindSafe(work));
    CONTAINED.set(CONTAINED.get() - 1);
    result.map_err(|said| {
        let text = said.downcast_ref::<&str>().map(|s| (*s).to_string());
        let text = text.or_else(|| said.downcast_ref::<String>().cloned());
        text.unwrap_or_else(|| "sans explication".into())
    })
}

/// Whether a panic of this thread, right now, would be contained.
#[must_use]
pub fn is_contained() -> bool {
    CONTAINED.get() > 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panic_is_only_an_error() {
        assert_eq!(contain(|| 3), Ok(3));
        assert!(!is_contained());
        let result = contain(|| {
            assert!(is_contained());
            // Within another, which does not notice.
            assert_eq!(
                contain(|| panic!("tout {}", "faux")),
                Err::<(), _>("tout faux".into())
            );
            assert!(is_contained());
            panic!("encore")
        });
        assert_eq!(result, Err::<(), _>("encore".into()));
        assert!(!is_contained());
    }
}
