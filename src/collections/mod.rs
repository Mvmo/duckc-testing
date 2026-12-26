//! Containers that know nothing about Duck:
//! [`FxHashMap`] and [`FxHashSet`] with a fast hash, and [`IndexVec`], a vector indexed by an ID type.

mod hash;
#[macro_use]
mod index_vec;

pub use hash::{FxHashMap, FxHashSet, FxHasher};
pub use index_vec::{IndexVec, TypedIndex};
