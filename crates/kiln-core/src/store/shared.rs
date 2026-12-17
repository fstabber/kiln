use serde::{Deserialize, Serialize};
use std::ops::{Deref, DerefMut};
use std::sync::Arc;

/// A value shared with earlier snapshots of the store. Cloning copies a
/// pointer; the first change after a clone copies only this value, so a saved
/// snapshot keeps what it saw and the writer can tell what changed.
///
/// Mutable access is what copies: read through `&` where nothing changes.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Shared<T>(Arc<T>);

impl<T> Shared<T> {
    pub fn new(value: T) -> Self {
        Self(Arc::new(value))
    }

    /// Whether both are the same value, unchanged since one was cloned from the other.
    pub fn same(a: &Self, b: &Self) -> bool {
        Arc::ptr_eq(&a.0, &b.0)
    }
}

impl<T> Clone for Shared<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T> From<T> for Shared<T> {
    fn from(value: T) -> Self {
        Self::new(value)
    }
}

impl<T> Deref for Shared<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T: Clone> DerefMut for Shared<T> {
    fn deref_mut(&mut self) -> &mut T {
        Arc::make_mut(&mut self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changes_copy_only_the_changed_value() {
        let mut live = vec![Shared::new(vec![1]), Shared::new(vec![2])];
        let saved = live.clone();
        assert!(live.iter().zip(&saved).all(|(a, b)| Shared::same(a, b)));
        live[1].push(3);
        assert!(Shared::same(&live[0], &saved[0]));
        assert!(!Shared::same(&live[1], &saved[1]));
        assert_eq!((&*saved[1], &*live[1]), (&vec![2], &vec![2, 3]));
    }
}
