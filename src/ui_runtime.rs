use tokio::task::JoinSet;

use crate::config::{Config, ConfigStore};
use crate::device::{AndroidApp, Device};

#[derive(Debug)]
pub struct PowerOperationOutcome {
    pub device: Option<Device>,
    pub message: String,
}

#[derive(Debug)]
pub enum UiEvent {
    Config {
        generation: u64,
        result: Result<Config, String>,
    },
    Devices {
        generation: u64,
        result: Result<Vec<Device>, String>,
    },
    Apps {
        generation: u64,
        serial: String,
        result: Result<Vec<AndroidApp>, String>,
    },
    AppOverrides {
        generation: u64,
        package: String,
        result: Result<crate::config::AppOverrides, String>,
    },
    Operation {
        generation: u64,
        refresh_apps: bool,
        result: Result<String, String>,
    },
    PowerOperation {
        generation: u64,
        result: Result<PowerOperationOutcome, String>,
    },
}

pub(crate) struct UiRuntime {
    jobs: JoinSet<UiEvent>,
    next_generation: u64,
    device_slots: std::sync::Arc<tokio::sync::Semaphore>,
}

impl UiRuntime {
    pub fn new() -> Self {
        Self {
            jobs: JoinSet::new(),
            next_generation: 0,
            device_slots: std::sync::Arc::new(tokio::sync::Semaphore::new(4)),
        }
    }

    fn generation(&mut self) -> u64 {
        self.next_generation = self.next_generation.wrapping_add(1);
        self.next_generation
    }

    pub fn spawn_devices(&mut self) -> u64 {
        let generation = self.generation();
        let slots = self.device_slots.clone();
        self.jobs.spawn(async move {
            let result = async {
                let _permit = slots
                    .acquire_owned()
                    .await
                    .map_err(|error| error.to_string())?;
                crate::device::ready_devices()
                    .await
                    .map_err(|error| error.to_string())
            }
            .await;
            UiEvent::Devices { generation, result }
        });
        generation
    }

    pub fn spawn_config(&mut self, store: ConfigStore) -> u64 {
        let generation = self.generation();
        self.jobs.spawn(async move {
            UiEvent::Config {
                generation,
                result: store.load().await.map_err(|error| error.to_string()),
            }
        });
        generation
    }

    pub fn spawn_apps(&mut self, device: Device) -> u64 {
        let generation = self.generation();
        let serial = device.serial.clone();
        let slots = self.device_slots.clone();
        self.jobs.spawn(async move {
            let result = async {
                let _permit = slots
                    .acquire_owned()
                    .await
                    .map_err(|error| error.to_string())?;
                crate::device::list_apps(&device)
                    .await
                    .map_err(|error| error.to_string())
            }
            .await;
            UiEvent::Apps {
                generation,
                serial,
                result,
            }
        });
        generation
    }

    pub fn spawn_app_overrides(&mut self, store: ConfigStore, package: String) -> u64 {
        let generation = self.generation();
        self.jobs.spawn(async move {
            UiEvent::AppOverrides {
                generation,
                package: package.clone(),
                result: store
                    .load_app(&package)
                    .await
                    .map_err(|error| error.to_string()),
            }
        });
        generation
    }

    pub fn spawn_operation<F>(&mut self, future: F) -> u64
    where
        F: std::future::Future<Output = Result<String, String>> + Send + 'static,
    {
        self.spawn_operation_with_refresh(future, true)
    }

    pub fn spawn_operation_without_app_refresh<F>(&mut self, future: F) -> u64
    where
        F: std::future::Future<Output = Result<String, String>> + Send + 'static,
    {
        self.spawn_operation_with_refresh(future, false)
    }

    fn spawn_operation_with_refresh<F>(&mut self, future: F, refresh_apps: bool) -> u64
    where
        F: std::future::Future<Output = Result<String, String>> + Send + 'static,
    {
        let generation = self.generation();
        self.jobs.spawn(async move {
            UiEvent::Operation {
                generation,
                refresh_apps,
                result: future.await,
            }
        });
        generation
    }

    pub fn spawn_power_operation<F>(&mut self, future: F) -> u64
    where
        F: std::future::Future<Output = Result<PowerOperationOutcome, String>> + Send + 'static,
    {
        let generation = self.generation();
        self.jobs.spawn(async move {
            UiEvent::PowerOperation {
                generation,
                result: future.await,
            }
        });
        generation
    }

    pub async fn next(&mut self) -> Option<Result<UiEvent, tokio::task::JoinError>> {
        self.jobs.join_next().await
    }

    pub fn has_jobs(&self) -> bool {
        !self.jobs.is_empty()
    }
}
