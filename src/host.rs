use std::path::PathBuf;

#[derive(Clone, Debug)]
pub struct HostConfig {
    pub id: u64,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
}

fn config_path() -> PathBuf {
    #[cfg(windows)]
    let base = std::env::var("APPDATA").unwrap_or_else(|_| ".".to_string());
    #[cfg(not(windows))]
    let base = std::env::var("HOME").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(base).join("zapterm").join("hosts.txt")
}

pub fn load_hosts() -> Vec<HostConfig> {
    let Ok(content) = std::fs::read_to_string(config_path()) else {
        return Vec::new();
    };
    content
        .lines()
        .filter_map(|line| {
            let parts: Vec<&str> = line.split('\t').collect();
            if parts.len() < 6 {
                return None;
            }
            Some(HostConfig {
                id: parts[0].parse().ok()?,
                name: parts[1].to_string(),
                host: parts[2].to_string(),
                port: parts[3].parse().unwrap_or(22),
                username: parts[4].to_string(),
                password: parts[5].to_string(),
            })
        })
        .collect()
}

pub fn save_hosts(hosts: &[HostConfig]) {
    let path = config_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut content = String::new();
    for h in hosts {
        let name = h.name.replace(['\t', '\n'], " ");
        let host = h.host.replace(['\t', '\n'], " ");
        let username = h.username.replace(['\t', '\n'], " ");
        let password = h.password.replace(['\t', '\n'], " ");
        content.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\t{}\n",
            h.id, name, host, h.port, username, password
        ));
    }
    let _ = std::fs::write(path, content);
}
