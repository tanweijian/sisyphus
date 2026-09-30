//! Backend-independent persisted business row models.
pub mod projects {
    pub mod favorites;
    pub mod members;
    pub mod pipelines;
    pub mod repository;
    pub mod scm_credentials;
    pub mod secrets;
    pub mod triggers;
}
pub mod execution {
    pub mod builds;
    pub mod jobs;
}
pub mod security {
    pub mod audit;
    pub mod sessions;
    pub mod tokens;
    pub mod users;
}
pub mod smtp_config;
