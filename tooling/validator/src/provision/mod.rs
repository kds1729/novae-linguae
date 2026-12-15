//! Declarative infrastructure provisioning (evolution/gcp-provisioning-poc): the layer-2
//! mechanism behind the `nl-provision` binary — the planner, the kitchen that executes plans,
//! and the provisioning command and scrub over the module's records. It sits ON the language:
//! plans are checked by `crate::check_plan`, operations run through the ordinary evaluator and
//! effect boundary. Nothing here chooses or searches; it does exactly what its records say.

pub mod planner;
pub mod kitchen;
pub mod command;
pub mod credentials;
