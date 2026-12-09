// Copyright 2018 Pants project contributors (see CONTRIBUTORS.md).
// Licensed under the Apache License, Version 2.0 (see LICENSE).

use std::sync::atomic;

use pyo3::prelude::*;
use pyo3::types::PyDict;

use crate::python::{Key, TypeId};

///
/// A struct that encapsulates interning of python `Value`s as comparable `Key`s.
///
/// To minimize the total amount of time spent in python code comparing objects (represented on
/// the rust side of the FFI boundary as `Value` instances) to one another, this API supports
/// memoizing `Value`s as `Key`s.
///
/// Creating a `Key` involves interning a `Value` under a (private) `InternKey` struct which
/// implements `Hash` and `Eq` using the precomputed python `__hash__` for the `Value` and
/// delegating to python's `__eq__`, respectively.
///
/// Currently `Value`s are interned indefinitely as `Key`s, meaning that they can never
/// be collected: it's possible that this can eventually be improved by either:
///
///   1) switching to directly linking-against or embedding python, such that the `Value`
///      type goes away in favor of direct usage of a python object wrapper struct.
///   2) This structure might begin storing weak-references to `Key`s and/or `Value`s, which
///      would allow the associated `Value` handles to be dropped when they were no longer used.
///      The challenge to this approach is that it would make it more difficult to pass
///      `Key`/`Value` instances across the FFI boundary.
///   3) `Value` could implement `Eq`/`Hash` directly via extern calls to python (although we've
///      avoided doing this so far because it would hide a relatively expensive operation behind
///      those usually-inexpensive traits).
///
/// Interning takes no Rust locks: it relies on each shard's `setdefault` being a single dict
/// operation (see `key_insert`), so any number of threads attached to Python may intern at once.
///
pub struct Interns {
    // Mappings between Python objects and integer ids, sharded by Python hash. On free-threaded
    // builds each dict has its own mutex, so a single dict would serialize every engine thread that
    // interns a value. Equal values have equal hashes, so they always land in the same shard.
    shards: Box<[Py<PyDict>]>,
    id_generator: atomic::AtomicU64,
}

const SHARD_BITS: u32 = 6;

impl Interns {
    pub fn new() -> Self {
        Self {
            shards: Python::attach(|py| {
                (0..1 << SHARD_BITS)
                    .map(|_| PyDict::new(py).unbind())
                    .collect()
            }),
            id_generator: atomic::AtomicU64::default(),
        }
    }

    fn shard(&self, v: &Bound<'_, PyAny>) -> PyResult<&Py<PyDict>> {
        // The top bits of the hashes of small ints and of identity-hashed objects barely vary, so
        // mix all the bits into them before taking the top ones.
        let mixed = (v.hash()? as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        Ok(&self.shards[(mixed >> (64 - SHARD_BITS)) as usize])
    }

    pub fn key_insert(&self, py: Python, v: Py<PyAny>) -> PyResult<Key> {
        let (id, type_id): (u64, TypeId) = {
            let v = v.bind(py);
            let keys = self.shard(v)?.bind(py);
            // `setdefault` is a single dict operation, so the check-and-assign is atomic on
            // free-threaded builds (a separate get-then-set lets two threads mint distinct ids
            // for equal values, breaking Key's id-based equality). A lost race only wastes an id.
            let candidate = self.id_generator.fetch_add(1, atomic::Ordering::Relaxed);
            let id: u64 = keys
                .call_method1(pyo3::intern!(py, "setdefault"), (v, candidate))?
                .extract()?;
            (id, TypeId::new(&v.get_type()))
        };

        Ok(Key::new(id, type_id, v.into()))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::sync::Barrier;

    use pyo3::prelude::*;
    use pyo3::types::{PyString, PyTuple};

    use super::Interns;
    use crate::python::Key;

    const THREADS: usize = 16;
    const DISTINCT: i64 = 256;

    /// Fresh objects on every call, so threads intern equal values that are never the same object.
    /// The last three (`1`, `1.0`, `True`) are equal to each other; every other pair is unequal,
    /// including `-1` and `-2`, which share a Python hash.
    fn values(py: Python<'_>) -> Vec<Bound<'_, PyAny>> {
        let mut values = Vec::new();
        for i in 0..DISTINCT {
            values.push(PyString::new(py, &format!("value-{i}")).into_any());
            values.push(
                (1_000_000_000_000 + i)
                    .into_pyobject(py)
                    .unwrap()
                    .into_any(),
            );
            values.push(
                PyTuple::new(
                    py,
                    [
                        i.into_pyobject(py).unwrap().into_any(),
                        PyString::new(py, "t").into_any(),
                    ],
                )
                .unwrap()
                .into_any(),
            );
        }
        values.push((-1_i64).into_pyobject(py).unwrap().into_any());
        values.push((-2_i64).into_pyobject(py).unwrap().into_any());
        values.push(1_i64.into_pyobject(py).unwrap().into_any());
        values.push(1.0_f64.into_pyobject(py).unwrap().into_any());
        values.push(true.into_pyobject(py).unwrap().to_owned().into_any());
        values
    }

    #[test]
    fn equal_values_interned_concurrently_share_one_id() {
        Python::initialize();
        let interns = Interns::new();
        let barrier = Barrier::new(THREADS);

        let per_thread: Vec<Vec<Key>> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..THREADS)
                .map(|_| {
                    scope.spawn(|| {
                        Python::attach(|py| {
                            let values = values(py);
                            py.detach(|| barrier.wait());
                            values
                                .into_iter()
                                .map(|v| interns.key_insert(py, v.unbind()).unwrap())
                                .collect::<Vec<_>>()
                        })
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });

        let first = &per_thread[0];
        for keys in &per_thread[1..] {
            assert!(
                keys == first,
                "equal values got different ids on different threads"
            );
        }

        let (unequal, family) = first.split_at(first.len() - 3);
        assert_eq!(unequal.iter().collect::<HashSet<_>>().len(), unequal.len());
        assert!(family[0] == family[1] && family[1] == family[2]);
        assert!(!unequal.contains(&family[0]));
    }
}
