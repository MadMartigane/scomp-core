pub(crate) mod assistant;
pub(crate) mod auth;
pub(crate) mod memory;

pub(crate) const MEMORY_SERVER_NAME: &str = "scomp-memory";

pub(crate) fn storage_error(error: scomp_storage::StoreError) -> String {
    format!("storage error: {error}")
}
