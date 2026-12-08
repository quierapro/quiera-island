use crate::settings::PerformanceMetric;
use serde::Serialize;

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Snapshot {
    pub cpu: Option<f64>,
    pub memory_used: Option<u64>,
    pub memory_total: Option<u64>,
    pub gpu: Option<f64>,
    pub adapter: Option<String>,
    pub received: Option<f64>,
    pub sent: Option<f64>,
    pub processes: Vec<ProcessReading>,
}

#[derive(Serialize)]
pub(crate) struct ProcessReading {
    pub pid: u32,
    pub name: String,
    pub value: f64,
}

#[tauri::command]
pub(crate) async fn performance_snapshot(
    session: String,
    metric: PerformanceMetric,
    panel: bool,
) -> Result<Snapshot, String> {
    #[cfg(windows)]
    {
        tauri::async_runtime::spawn_blocking(move || {
            crate::platform::sample_performance(session, metric, panel)
        })
        .await
        .map_err(|error| error.to_string())
    }

    #[cfg(not(windows))]
    {
        let _ = (session, metric, panel);
        Ok(Snapshot::default())
    }
}

#[tauri::command]
pub(crate) fn open_task_manager() -> Result<(), String> {
    #[cfg(windows)]
    {
        crate::platform::launch_task_manager()
    }

    #[cfg(not(windows))]
    Err("Task Manager requires Windows".into())
}
