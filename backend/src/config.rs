use std::env;
use std::path::PathBuf;

#[derive(Clone, Debug)]
pub struct Config {
    pub port: u16,
    pub metrics_port: u16,
    pub user_agent: String,
    pub mock_data: bool,
    pub sde_dir: PathBuf,
    pub generated_dir: PathBuf,
    pub data_dir: PathBuf,
    pub static_dir: PathBuf,
    pub corpus_path: Option<PathBuf>,
    pub sso_client_id: String,
    pub sso_client_secret: String,
    pub sso_redirect_uri: String,
    pub sso_frontend_url: String,
    pub donate_url: String,
    pub donate_text: String,
    pub cors_allowed_origins: Vec<String>,
    pub log_level_debug: bool,
    pub bench_mock_names: bool,
}

fn env_str(key: &str, default: &str) -> String {
    env::var(key).unwrap_or_else(|_| default.to_string())
}

fn env_bool(key: &str) -> bool {
    matches!(
        env::var(key).unwrap_or_default().trim().to_lowercase().as_str(),
        "1" | "true" | "yes"
    )
}

fn sibling(rel: &str) -> PathBuf {
    // The crate lives in <repo>/rust-backend; the shared data lives in <repo>/backend.
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let repo = crate_dir.parent().unwrap_or(&crate_dir);
    repo.join(rel)
}

impl Config {
    pub fn from_env() -> Self {
        // Load .env from the current directory or the repository root, mirroring the Go boot sequence.
        for p in [".env", "../.env"] {
            if std::path::Path::new(p).exists() {
                dotenv_load(p);
                break;
            }
        }
        let user_agent_app = env_str("USER_AGENT_APP_NAME", "");
        let commit = env_str("COMMIT", "");
        let contact = env_str("USER_AGENT_CONTACT_INFO", "");
        let mut user_agent = if user_agent_app.is_empty() {
            "EvePvPRadar-Rust".to_string()
        } else {
            user_agent_app
        };
        if !commit.is_empty() {
            user_agent.push('/');
            user_agent.push_str(&commit);
        }
        if !contact.is_empty() {
            user_agent.push_str(" (");
            user_agent.push_str(&contact);
            user_agent.push(')');
        }
        let port = env::var("PORT").ok().and_then(|v| v.parse().ok()).unwrap_or(8080);
        if let Some(arg) = env::args().nth(1) {
            if let Ok(p) = arg.parse() {
                // stored below by shadowing
                return Self::build(port, p, user_agent);
            }
        }
        let metrics_port = env::var("METRICS_PORT").ok().and_then(|v| v.parse().ok()).unwrap_or(9090);
        Self::build(port, metrics_port, user_agent)
    }

    fn build(port: u16, metrics_port: u16, user_agent: String) -> Self {
        let cors_allowed_origins = env_str("CORS_ALLOWED_ORIGINS", "")
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        let sde_dir = env::var("SDE_DIR").map(PathBuf::from).unwrap_or_else(|_| sibling("backend/sde"));
        let generated_dir = env::var("GENERATED_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| sibling("backend/generated"));
        let data_dir = env::var("DATA_DIR").map(PathBuf::from).unwrap_or_else(|_| sibling("backend/data"));
        let static_dir = env::var("STATIC_DIR").map(PathBuf::from).unwrap_or_else(|_| sibling("backend/static"));
        let corpus_path = env::var("KILL_CORPUS").ok().filter(|s| !s.is_empty()).map(PathBuf::from);
        Self {
            port,
            metrics_port,
            user_agent,
            mock_data: env_bool("MOCK_DATA"),
            sde_dir,
            generated_dir,
            data_dir,
            static_dir,
            corpus_path,
            sso_client_id: env_str("EVE_SSO_CLIENT_ID", ""),
            sso_client_secret: env_str("EVE_SSO_CLIENT_SECRET", ""),
            sso_redirect_uri: env_str("EVE_SSO_REDIRECT_URI", "http://localhost:8080/api/auth/callback"),
            sso_frontend_url: env_str("EVE_SSO_FRONTEND_URL", "http://localhost:8888"),
            donate_url: env_str("DONATE_URL", ""),
            donate_text: env_str("DONATE_TEXT", ""),
            cors_allowed_origins,
            log_level_debug: env_str("LOG_LEVEL", "").trim().eq_ignore_ascii_case("debug"),
            bench_mock_names: env_bool("BENCH_MOCK_NAMES"),
        }
    }
}

/// Minimal .env reader: KEY=VALUE lines, optional quotes, ignores comments.
pub fn dotenv_load(path: &str) {
    let Ok(text) = std::fs::read_to_string(path) else { return };
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        let k = k.trim();
        if k.is_empty() || env::var_os(k).is_some() {
            continue;
        }
        let mut v = v.trim().to_string();
        if (v.starts_with('"') && v.ends_with('"') && v.len() >= 2)
            || (v.starts_with('\'') && v.ends_with('\'') && v.len() >= 2)
        {
            v = v[1..v.len() - 1].to_string();
        }
        env::set_var(k, v);
    }
}
