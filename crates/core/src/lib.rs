//! Pure SQL logic for DBlazar: lexing, statement splitting, dialect knowledge, the schema
//! index, scope-aware completion and compact result storage. No UI, no database I/O.

pub mod complete;
pub mod dialect;
pub mod lexer;
pub mod result;
pub mod schema;
pub mod split;

pub use dialect::Dialect;
