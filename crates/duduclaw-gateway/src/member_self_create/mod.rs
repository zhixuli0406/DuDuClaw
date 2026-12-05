//! Member-created employees: pure creation policy; RPCs own identity and storage.

pub mod policy;

pub mod settings;

pub(crate) mod create;

#[cfg(test)]
mod publish_tests;
