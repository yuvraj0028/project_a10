#[derive(Debug, Clone, Default)]
pub struct HealthSnapshot {
    pub app_running: bool,
    pub db_ok: bool,
    pub last_error: Option<String>,
}
