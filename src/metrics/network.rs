//! Réseau, sans droits admin :
//! - débit : compteurs de l'interface utilisée pour joindre l'hôte de ping
//!   (`GetBestInterface` + `GetIfEntry2`, zéro allocation par mesure)
//! - ping : `IcmpSendEcho` (API ICMP de Windows : pas de raw socket, pas d'admin),
//!   dans un thread dédié pour ne jamais bloquer le collecteur.

use crate::shared::{NA, Shared, Snapshot};
use std::net::{Ipv4Addr, SocketAddr, ToSocketAddrs};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::Win32::NetworkManagement::IpHelper::*;

pub struct Throughput {
    if_index: u32,
    last: Option<(Instant, u64, u64)>,
    next_route_check: Instant,
}

impl Throughput {
    pub fn new() -> Self {
        Self { if_index: 0, last: None, next_route_check: Instant::now() }
    }

    /// `Err` si l'interface a disparu (VPN coupé, Wi-Fi changé) : la sonde est
    /// recréée et l'interface re-détectée.
    pub fn sample(&mut self, s: &mut Snapshot, dest: Option<Ipv4Addr>) -> Result<(), &'static str> {
        let now = Instant::now();
        if now >= self.next_route_check {
            // L'interface active peut changer (Wi-Fi <-> Ethernet, VPN).
            let ip = dest.unwrap_or(Ipv4Addr::new(1, 1, 1, 1));
            let mut idx = 0u32;
            if unsafe { GetBestInterface(u32::from_ne_bytes(ip.octets()), &mut idx) } == 0 && idx != self.if_index {
                self.if_index = idx;
                self.last = None;
            }
            self.next_route_check = now + Duration::from_secs(10);
        }
        s.net_down_bps = NA;
        s.net_up_bps = NA;
        if self.if_index == 0 {
            return Ok(()); // hors ligne : pas une panne
        }
        let mut row = MIB_IF_ROW2 { InterfaceIndex: self.if_index, ..Default::default() };
        if unsafe { GetIfEntry2(&mut row) }.is_err() {
            self.last = None;
            self.next_route_check = now; // re-détecte l'interface au prochain tour
            return Err("GetIfEntry2 a échoué (interface disparue ?)");
        }
        let (rx, tx) = (row.InOctets, row.OutOctets);
        if let Some((t0, rx0, tx0)) = self.last {
            let dt = now.duration_since(t0).as_secs_f64();
            if dt > 0.05 {
                s.net_down_bps = (rx.saturating_sub(rx0) as f64 / dt) as f32;
                s.net_up_bps = (tx.saturating_sub(tx0) as f64 / dt) as f32;
            }
        }
        self.last = Some((now, rx, tx));
        Ok(())
    }
}

/// Résout l'hôte de ping (IPv4 littérale ou nom DNS). Appelé seulement quand
/// la config change ou toutes les 5 min.
pub fn resolve(host: &str) -> Option<Ipv4Addr> {
    let host = host.trim();
    if let Ok(ip) = host.parse::<Ipv4Addr>() {
        return Some(ip);
    }
    (host, 0).to_socket_addrs().ok()?.find_map(|a| match a {
        SocketAddr::V4(v4) => Some(*v4.ip()),
        SocketAddr::V6(_) => None,
    })
}

pub fn spawn_ping(shared: Arc<Shared>) -> Option<JoinHandle<()>> {
    std::thread::Builder::new()
        .name("ping".into())
        .spawn(move || ping_loop(shared))
        .map_err(|e| crate::log_error!("Thread ping impossible à créer : {e}"))
        .ok()
}

fn ping_loop(shared: Arc<Shared>) {
    let Ok(icmp) = (unsafe { IcmpCreateFile() }) else {
        crate::log_warn!("Ping: IcmpCreateFile a échoué");
        return;
    };
    let payload = [0x50u8; 32];
    // Réponse = ICMP_ECHO_REPLY + payload + 8 octets (cf. doc IcmpSendEcho)
    let mut reply = [0u64; (size_of::<ICMP_ECHO_REPLY>() + 32 + 8 + 64) / 8];
    let mut gen_seen = 0;
    let (mut enabled, mut host, mut interval) = (false, String::new(), Duration::from_secs(2));
    let mut target: Option<Ipv4Addr> = None;
    let mut resolved_at: Option<Instant> = None; // None = à résoudre maintenant
    let mut warned = false;

    while !shared.should_quit() {
        let g = shared.config_gen.load(Ordering::Acquire);
        if g != gen_seen {
            gen_seen = g;
            let cfg = shared.config_snapshot();
            enabled = cfg.metrics.network;
            interval = Duration::from_millis(cfg.metrics.ping_interval_ms as u64);
            if cfg.metrics.ping_host != host {
                host = cfg.metrics.ping_host;
                target = None;
                warned = false;
                resolved_at = None;
            }
        }
        if !enabled || host.trim().is_empty() {
            shared.ping_ms_x10.store(u32::MAX, Ordering::Relaxed);
            std::thread::park_timeout(Duration::from_millis(500));
            continue;
        }
        // Résolution DNS : toutes les 5 min, ou toutes les 30 s tant qu'elle
        // échoue (hors ligne) — sans spammer le journal ni le DNS.
        let retry = if target.is_some() { Duration::from_secs(300) } else { Duration::from_secs(30) };
        if resolved_at.is_none_or(|t| t.elapsed() > retry) {
            let r = resolve(&host);
            resolved_at = Some(Instant::now());
            if r.is_some() {
                target = r;
                warned = false;
            } else if target.is_none() && !warned {
                crate::log_warn!("Ping: impossible de résoudre « {host} » (nouvel essai toutes les 30 s)");
                warned = true;
            }
        }
        let value = target.map_or(u32::MAX, |ip| unsafe {
            let n = IcmpSendEcho(
                icmp,
                u32::from_ne_bytes(ip.octets()),
                payload.as_ptr() as *const _,
                payload.len() as u16,
                None,
                reply.as_mut_ptr() as *mut _,
                (reply.len() * 8) as u32,
                1000,
            );
            let r = &*(reply.as_ptr() as *const ICMP_ECHO_REPLY);
            if n > 0 && r.Status == 0 { r.RoundTripTime.saturating_mul(10) } else { u32::MAX }
        });
        shared.ping_ms_x10.store(value, Ordering::Relaxed);
        std::thread::park_timeout(interval);
    }
    unsafe {
        let _ = IcmpCloseHandle(icmp);
    }
}
