use serde::{Deserialize, Serialize};
use std::net::Ipv4Addr;
use std::process::Command;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct NetAdapterOption {
    pub name: String,
    pub ip: String,
    pub prefix_length: u8,
    pub broadcast_ip: String,
    pub is_recommended: bool,
}

#[derive(Debug, Deserialize)]
struct PsNetIpRow {
    #[serde(rename = "InterfaceAlias")]
    interface_alias: Option<String>,
    #[serde(rename = "IPAddress")]
    ip_address: Option<String>,
    #[serde(rename = "PrefixLength")]
    prefix_length: Option<u8>,
}

pub fn compute_broadcast_from_prefix(ip: Ipv4Addr, prefix_len: u8) -> Ipv4Addr {
    let mask = if prefix_len == 0 {
        0u32
    } else if prefix_len >= 32 {
        u32::MAX
    } else {
        !0u32 << (32 - prefix_len)
    };
    let ip_u32 = u32::from(ip);
    Ipv4Addr::from(ip_u32 | !mask)
}

pub fn is_recommended_adapter(name: &str, ip: Ipv4Addr) -> bool {
    if ip.is_loopback() || ip.is_link_local() {
        return false;
    }
    let lower = name.to_ascii_lowercase();
    !(lower.contains("vethernet")
        || lower.contains("wsl")
        || lower.contains("hyper-v")
        || lower.contains("bluetooth")
        || lower.contains("happ")
        || lower.contains("sing-tun")
        || lower.contains("outline")
        || lower.contains("wireguard")
        || lower.contains("wintun")
        || lower.contains("tap-windows"))
}

pub fn list_network_adapters() -> Vec<NetAdapterOption> {
    let ps_exe = powershell_path();
    let script = "[Console]::OutputEncoding=[System.Text.Encoding]::UTF8; Get-NetIPAddress -AddressFamily IPv4 | Where-Object { $_.IPAddress -ne '127.0.0.1' } | Select-Object InterfaceAlias,IPAddress,PrefixLength | ConvertTo-Json -Compress";

    let mut cmd = Command::new(&ps_exe);
    cmd.args(["-NoProfile", "-NonInteractive", "-Command", script]);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let Ok(output) = cmd.output() else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }

    let raw = String::from_utf8_lossy(&output.stdout);
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }

    let rows: Vec<PsNetIpRow> = if trimmed.starts_with('[') {
        serde_json::from_str(trimmed).unwrap_or_default()
    } else if trimmed.starts_with('{') {
        serde_json::from_str::<PsNetIpRow>(trimmed)
            .map(|r| vec![r])
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    let mut adapters = Vec::new();
    for row in rows {
        let Some(ip_str) = row.ip_address else {
            continue;
        };
        let Ok(ip) = ip_str.trim().parse::<Ipv4Addr>() else {
            continue;
        };
        let name = row
            .interface_alias
            .unwrap_or_else(|| "Адаптер".to_string())
            .trim()
            .to_string();
        let prefix = row.prefix_length.unwrap_or(24).min(32);
        let broadcast_ip = compute_broadcast_from_prefix(ip, prefix).to_string();
        let is_recommended = is_recommended_adapter(&name, ip);

        adapters.push(NetAdapterOption {
            name,
            ip: ip.to_string(),
            prefix_length: prefix,
            broadcast_ip,
            is_recommended,
        });
    }

    adapters.sort_by(|a, b| {
        b.is_recommended
            .cmp(&a.is_recommended)
            .then(a.name.cmp(&b.name))
    });
    adapters
}

pub fn powershell_path() -> String {
    if let Ok(root) = std::env::var("SystemRoot") {
        if !root.trim().is_empty() {
            return format!(r"{root}\System32\WindowsPowerShell\v1.0\powershell.exe");
        }
    }
    r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn broadcast_calculation_matches_ipv4_subnets() {
        assert_eq!(
            compute_broadcast_from_prefix(Ipv4Addr::new(192, 168, 1, 10), 24),
            Ipv4Addr::new(192, 168, 1, 255)
        );
        assert_eq!(
            compute_broadcast_from_prefix(Ipv4Addr::new(26, 10, 20, 30), 8),
            Ipv4Addr::new(26, 255, 255, 255)
        );
        assert_eq!(
            compute_broadcast_from_prefix(Ipv4Addr::new(172, 20, 16, 1), 20),
            Ipv4Addr::new(172, 20, 31, 255)
        );
    }

    #[test]
    fn filters_apipa_and_virtual_adapters() {
        assert!(is_recommended_adapter(
            "Беспроводная сеть",
            Ipv4Addr::new(192, 168, 1, 10)
        ));
        assert!(is_recommended_adapter(
            "Radmin VPN",
            Ipv4Addr::new(26, 10, 20, 30)
        ));
        assert!(!is_recommended_adapter(
            "Беспроводная сеть 4",
            Ipv4Addr::new(169, 254, 1, 2)
        ));
        assert!(!is_recommended_adapter(
            "vEthernet (WSL (Hyper-V firewall))",
            Ipv4Addr::new(172, 20, 16, 1)
        ));
        assert!(!is_recommended_adapter(
            "happ-tun",
            Ipv4Addr::new(198, 18, 0, 1)
        ));
    }
}
