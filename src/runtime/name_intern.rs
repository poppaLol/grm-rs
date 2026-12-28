//! One `'static` copy of each schema name a run-time query uses (issue #233).
//!
//! The engine's query types hold names as `&'static str`
//! (`NodeMatch::labels`, `HopMatch::rel_type`, `HopMatch::end_labels` and
//! `PropertyFilter::key` in `crate::dsl`), because the queries the macros
//! build name their models at compile time. A query built at run time has
//! only the owned `String`s of the schema catalogue, and the only way to turn
//! one into a `&'static str` is to leak it.
//!
//! Leaking a fresh copy for every query made a service grow with every
//! traversing read. Here each distinct name is leaked once and the same copy
//! is handed out from then on.
//!
//! # What bounds the memory
//!
//! Nothing is ever removed, so the table holds every distinct name it has
//! been given since the process started. Its callers give it only names that
//! are in the schema catalogue when the query is built: the label of a model,
//! the type of a link and the name of a declared field. A filter on a name
//! that is not a declared field is refused before its name gets here, so the
//! text of a request cannot add to the table.
//!
//! A schema can be redefined while the service runs, so the bound is the
//! number of distinct names ever defined in this process, not the size of the
//! schema today. A name that is dropped from the schema keeps its entry.
//! Whoever may define schema may therefore grow the table, by as much as the
//! names they define, exactly as they grow the catalogue itself.
//!
//! # Locking
//!
//! Queries on every thread share the table. A name that is already there,
//! which is every name after the first query that uses it, is found under the
//! read lock, which readers do not hold against each other, and held only for
//! one hash lookup. The write lock is taken only the first time a name is
//! seen. A poisoned lock is used as it is: an entry is inserted whole or not
//! at all, so a panic elsewhere cannot leave the table half changed.

use std::collections::HashMap;
use std::sync::{OnceLock, PoisonError, RwLock};

/// Each name with its one-element label slice. The key and the element of
/// the slice are the same leaked string.
type Names = HashMap<&'static str, &'static [&'static str]>;

#[derive(Default)]
struct NameInterner {
    names: RwLock<Names>,
}

impl NameInterner {
    fn labels(&self, name: &str) -> &'static [&'static str] {
        if let Some(labels) = self
            .names
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(name)
        {
            return labels;
        }

        let mut names = self.names.write().unwrap_or_else(PoisonError::into_inner);
        // Another thread may have added the name between the two locks.
        if let Some(labels) = names.get(name) {
            return labels;
        }
        let labels: &'static [&'static str] =
            Box::leak(Box::new([&*Box::leak(Box::<str>::from(name))]));
        names.insert(labels[0], labels);
        labels
    }

    fn len(&self) -> usize {
        self.names
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }
}

fn interner() -> &'static NameInterner {
    static INTERNER: OnceLock<NameInterner> = OnceLock::new();
    INTERNER.get_or_init(NameInterner::default)
}

/// The process-wide `'static` copy of a schema name. Give this only a name
/// taken from the schema catalogue, never text from a request: see the
/// module documentation for why.
pub(crate) fn intern_name(name: &str) -> &'static str {
    interner().labels(name)[0]
}

/// The process-wide one-element label slice for a model's label. The same
/// rule as [`intern_name`] applies.
pub(crate) fn intern_labels(label: &str) -> &'static [&'static str] {
    interner().labels(label)
}

/// How many distinct names have been interned since the process started.
pub(crate) fn interned_name_count() -> usize {
    interner().len()
}

#[cfg(test)]
mod tests {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::Arc;
    use std::thread;

    use super::*;

    #[test]
    fn a_name_is_copied_once_and_the_same_copy_is_returned() {
        let interner = NameInterner::default();
        let asked = String::from("Person");

        let first = interner.labels(&asked);
        let again = interner.labels(&String::from("Person"));

        assert_eq!(first, ["Person"]);
        assert!(std::ptr::eq(first, again));
        assert!(std::ptr::eq(first[0], again[0]));
        assert!(!std::ptr::eq(first[0], asked.as_str()));
        assert_eq!(interner.len(), 1);

        interner.labels("KNOWS");
        assert_eq!(interner.len(), 2);
    }

    #[test]
    fn threads_asking_for_the_same_new_names_get_one_copy_each() {
        let interner = Arc::new(NameInterner::default());
        let handles = (0..8)
            .map(|_| {
                let interner = Arc::clone(&interner);
                thread::spawn(move || {
                    (0..200)
                        .map(|n| interner.labels(&format!("Model{}", n % 20)).as_ptr() as usize)
                        .collect::<Vec<_>>()
                })
            })
            .collect::<Vec<_>>();
        let seen = handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect::<Vec<_>>();

        assert_eq!(interner.len(), 20);
        for other in &seen[1..] {
            assert_eq!(other, &seen[0]);
        }
    }

    #[test]
    fn a_poisoned_lock_still_serves_and_still_learns_names() {
        let interner = NameInterner::default();
        let known = interner.labels("Known");

        let panicked = catch_unwind(AssertUnwindSafe(|| {
            let _held = interner.names.write().unwrap();
            panic!("poison the lock");
        }));
        assert!(panicked.is_err());
        assert!(interner.names.is_poisoned());

        assert!(std::ptr::eq(interner.labels("Known"), known));
        assert_eq!(interner.labels("New"), ["New"]);
        assert_eq!(interner.len(), 2);
    }
}
