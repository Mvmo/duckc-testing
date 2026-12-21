//! From syntax trees to Go source:
//! [`resolve`] maps every name to a [`DefId`](resolve::DefId), [`typechecker`] checks types, [`hir`] is the typed and desugared program,
//! and [`go`] translates it.
//! [`jsx_components`] turns client components into JavaScript modules, and [`inline_go`] searches `go { ... }` blocks.

pub(crate) mod inline_go;
pub(crate) mod resolve;
