use crate::config::Proxy;
use serde::Deserialize;
use std::collections::HashMap;
use tokio::sync::Mutex;
use tracing::warn;

// Define keystores
#[derive(Debug)]
pub(crate) enum Keystore {
    Internal(Mutex<HashMap<String, String>>),
    None,
}

// Possible backends
#[derive(Debug, Deserialize, Clone)]
pub(crate) enum Backends {
    None,
    Internal,
}

impl Keystore {
    pub(crate) fn new(config: Proxy) -> Self {
        match config.backend {
            // Internal (Creates hash map)
            Backends::Internal => Self::Internal(Mutex::new(HashMap::new())),
            // No backend
            Backends::None => {
                warn!("No keystore backend. Proxy has been disabled");
                Self::None
            }
        }
    }
}
