pub mod cyberlogic;
pub mod datalog;
pub mod evidence;
#[cfg(feature = "federation")]
pub mod federation;
pub mod model;
pub mod providers;
pub mod rich;
pub mod sal;
pub mod workflow;

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
