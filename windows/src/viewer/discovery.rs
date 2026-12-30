//! mDNS/DNS-SD LAN browser for `_vela._udp.local.` using `mdns-sd` so Windows Desktop Viewer
//! automatically discovers both Windows and macOS Vela hosts on the local network.

use crate::mdns::VELA_MDNS_SERVICE_TYPE;
use mdns_sd::{ServiceDaemon, ServiceEvent};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::thread::JoinHandle;
use std::time::Duration;

/// Live Vela host discovered on the LAN via mDNS (`_vela._udp.local.`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredHost {
    pub id: String,
    pub name: String,
    pub host_os: String,
    pub lan_ip: String,
    pub tailscale_ip: String,
    pub port: u16,
    pub fingerprint: String,
}

impl DiscoveredHost {
    pub fn primary_address(&self) -> String {
        if !self.lan_ip.is_empty() {
            crate::viewer::saved_hosts::format_endpoint(&self.lan_ip, self.port)
        } else if !self.tailscale_ip.is_empty() {
            crate::viewer::saved_hosts::format_endpoint(&self.tailscale_ip, self.port)
        } else {
            format!(":{}", self.port)
        }
    }
}

/// Background mDNS browser watching `_vela._udp.local.` while filtering out the local host itself.
pub struct MdnsHostBrowser {
    stop: Arc<AtomicBool>,
    hosts: Arc<Mutex<HashMap<String, DiscoveredHost>>>,
    thread: Option<JoinHandle<()>>,
}

impl MdnsHostBrowser {
    /// Starts browsing `_vela._udp.local.` on a background thread. Invokes `on_changed` whenever
    /// the discovered list changes (excluding any host matching `local_fingerprint`).
    pub fn start<F>(local_fingerprint: String, on_changed: F) -> Self
    where
        F: Fn(Vec<DiscoveredHost>) + Send + 'static,
    {
        let stop = Arc::new(AtomicBool::new(false));
        let hosts = Arc::new(Mutex::new(HashMap::<String, DiscoveredHost>::new()));
        let stop_bg = Arc::clone(&stop);
        let hosts_bg = Arc::clone(&hosts);
        let self_fp = local_fingerprint.trim().to_ascii_lowercase();

        let thread = std::thread::Builder::new()
            .name("vela-win-mdns-browser".to_string())
            .spawn(move || {
                let Ok(daemon) = ServiceDaemon::new() else {
                    return;
                };
                let Ok(receiver) = daemon.browse(VELA_MDNS_SERVICE_TYPE) else {
                    let _ = daemon.shutdown();
                    return;
                };

                while !stop_bg.load(Ordering::Relaxed) {
                    match receiver.recv_timeout(Duration::from_millis(350)) {
                        Ok(ServiceEvent::ServiceResolved(info)) => {
                            let fullname = info.get_fullname().to_string();
                            let props = info.get_properties();
                            let full_fp = props
                                .get_property_val_str("fullfp")
                                .or_else(|| props.get_property_val_str("fp"))
                                .unwrap_or("")
                                .trim()
                                .to_ascii_lowercase();
                            if !self_fp.is_empty()
                                && !full_fp.is_empty()
                                && (full_fp == self_fp
                                    || self_fp.starts_with(&full_fp)
                                    || full_fp.starts_with(&self_fp))
                            {
                                continue;
                            }

                            let mut lan_ip = props
                                .get_property_val_str("lan")
                                .unwrap_or("")
                                .trim()
                                .to_string();
                            let mut ts_ip = props
                                .get_property_val_str("ts")
                                .unwrap_or("")
                                .trim()
                                .to_string();
                            if lan_ip.is_empty() {
                                for addr in info.get_addresses() {
                                    if addr.is_ipv4() && !addr.is_loopback() {
                                        let s = addr.to_string();
                                        if s.starts_with("100.") {
                                            if ts_ip.is_empty() {
                                                ts_ip = s;
                                            }
                                        } else {
                                            lan_ip = s;
                                            break;
                                        }
                                    }
                                }
                            }
                            if lan_ip.is_empty() && ts_ip.is_empty() {
                                continue;
                            }

                            let port = props
                                .get_property_val_str("port")
                                .and_then(|p| p.trim().parse::<u16>().ok())
                                .filter(|&p| p > 0)
                                .unwrap_or_else(|| info.get_port());
                            let host_os = props
                                .get_property_val_str("os")
                                .unwrap_or("unknown")
                                .trim()
                                .to_ascii_lowercase();
                            let raw_instance = fullname
                                .strip_suffix(VELA_MDNS_SERVICE_TYPE)
                                .unwrap_or(&fullname)
                                .trim_end_matches('.')
                                .to_string();
                            let name = if raw_instance.is_empty() {
                                lan_ip.clone()
                            } else {
                                raw_instance
                            };

                            let entry = DiscoveredHost {
                                id: fullname.clone(),
                                name,
                                host_os,
                                lan_ip,
                                tailscale_ip: ts_ip,
                                port: if port == 0 { 47890 } else { port },
                                fingerprint: full_fp,
                            };

                            let snapshot = {
                                let mut guard = hosts_bg.lock().unwrap_or_else(|e| e.into_inner());
                                let changed = guard.get(&fullname) != Some(&entry);
                                if !changed {
                                    None
                                } else {
                                    guard.insert(fullname, entry);
                                    Some(sorted_snapshot(&guard))
                                }
                            };
                            if let Some(list) = snapshot {
                                on_changed(list);
                            }
                        }
                        Ok(ServiceEvent::ServiceRemoved(_, fullname)) => {
                            let snapshot = {
                                let mut guard = hosts_bg.lock().unwrap_or_else(|e| e.into_inner());
                                if guard.remove(&fullname).is_some() {
                                    Some(sorted_snapshot(&guard))
                                } else {
                                    None
                                }
                            };
                            if let Some(list) = snapshot {
                                on_changed(list);
                            }
                        }
                        Ok(_) => {}
                        Err(err) => {
                            if format!("{err:?}").contains("Disconnected") {
                                break;
                            }
                        }
                    }
                }

                let _ = daemon.stop_browse(VELA_MDNS_SERVICE_TYPE);
                let _ = daemon.shutdown();
            })
            .ok();

        Self {
            stop,
            hosts,
            thread,
        }
    }

    pub fn snapshot(&self) -> Vec<DiscoveredHost> {
        let guard = self.hosts.lock().unwrap_or_else(|e| e.into_inner());
        sorted_snapshot(&guard)
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

impl Drop for MdnsHostBrowser {
    fn drop(&mut self) {
        self.stop();
    }
}

fn sorted_snapshot(map: &HashMap<String, DiscoveredHost>) -> Vec<DiscoveredHost> {
    let mut list: Vec<DiscoveredHost> = map.values().cloned().collect();
    list.sort_by_key(|h| h.name.to_lowercase());
    list
}
