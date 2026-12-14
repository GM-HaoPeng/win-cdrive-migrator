//! Windows migration, restore, verification and explicit cleanup contracts.
pub mod cleanup;
pub mod exclusion;
pub mod junk;
pub mod lab;
pub mod legacy;
pub mod manifest;
pub mod native;
pub mod path;
pub mod preflight;
pub mod scanner;
pub mod settings;
pub mod transaction;
pub mod verifier;

pub type Result<T> = std::result::Result<T, String>;
