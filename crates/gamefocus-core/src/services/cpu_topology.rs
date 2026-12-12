use std::ffi::c_void;

use serde::Serialize;
use windows_sys::Win32::System::SystemInformation::{GetSystemInfo, SYSTEM_INFO};

use crate::native::win32::get_system_cpu_set_information_raw;

#[derive(Debug, Clone, Serialize)]
pub struct CpuTopologyInfo {
    pub logical_processor_count: usize,
    pub is_hybrid: bool,
    pub background_affinity_mask: usize,
    pub game_affinity_mask: usize,
    pub topology_summary: String,
}

impl Default for CpuTopologyInfo {
    fn default() -> Self {
        let count = logical_processor_count();
        Self {
            logical_processor_count: count,
            is_hybrid: false,
            background_affinity_mask: 0,
            game_affinity_mask: 0,
            topology_summary: format!("Потоков: {}", count),
        }
    }
}

pub fn logical_processor_count() -> usize {
    std::thread::available_parallelism()
        .map(|p| p.get())
        .unwrap_or_else(|_| unsafe {
            let mut info: SYSTEM_INFO = std::mem::zeroed();
            GetSystemInfo(&mut info);
            (info.dwNumberOfProcessors as usize).max(1)
        })
}

#[derive(Debug, Default, Clone, Copy)]
pub struct CpuTopologyService;

impl CpuTopologyService {
    pub fn detect(&self) -> CpuTopologyInfo {
        let total = logical_processor_count();
        if total <= 2 || total > 64 {
            return CpuTopologyInfo {
                logical_processor_count: total,
                is_hybrid: false,
                background_affinity_mask: 0,
                game_affinity_mask: 0,
                topology_summary: if total > 64 {
                    format!("Потоков: {} (>64, привязка отключена)", total)
                } else {
                    format!("Потоков: {}", total)
                },
            };
        }

        if let Some(hybrid) = Self::try_detect_hybrid(total) {
            return hybrid;
        }

        let bg_threads = (total / 2).max(2);
        let start_idx = total - bg_threads;
        let mut fallback_mask: u64 = 0;
        for i in start_idx..total {
            fallback_mask |= 1u64 << i;
        }

        CpuTopologyInfo {
            logical_processor_count: total,
            is_hybrid: false,
            background_affinity_mask: fallback_mask as usize,
            game_affinity_mask: 0,
            topology_summary: format!("Потоков: {} (последние {} для фона)", total, bg_threads),
        }
    }

    fn try_detect_hybrid(total: usize) -> Option<CpuTopologyInfo> {
        unsafe {
            let mut needed: u32 = 0;
            get_system_cpu_set_information_raw(std::ptr::null_mut(), 0, &mut needed);
            if needed == 0 {
                return None;
            }
            let mut buf = vec![0u8; needed as usize];
            let mut returned: u32 = 0;
            if !get_system_cpu_set_information_raw(
                buf.as_mut_ptr() as *mut c_void,
                needed,
                &mut returned,
            ) {
                return None;
            }

            let mut entries: Vec<(u8, u8)> = Vec::new();
            let mut offset = 0usize;
            while offset + 20 <= returned as usize {
                let size = i32::from_le_bytes(buf[offset..offset + 4].try_into().ok()?);
                let typ = i32::from_le_bytes(buf[offset + 4..offset + 8].try_into().ok()?);
                if size <= 0 {
                    break;
                }
                if typ == 0 {
                    let group = i16::from_le_bytes(buf[offset + 12..offset + 14].try_into().ok()?);
                    let logical_index = buf[offset + 14];
                    let efficiency_class = buf[offset + 18];
                    if group == 0 && logical_index < 64 {
                        entries.push((logical_index, efficiency_class));
                    }
                }
                offset += size as usize;
            }

            if entries.is_empty() {
                return None;
            }

            let min_eff = entries.iter().map(|e| e.1).min()?;
            let max_eff = entries.iter().map(|e| e.1).max()?;
            if max_eff <= min_eff {
                return None;
            }

            let mut e_mask: u64 = 0;
            let mut e_count = 0usize;
            let mut p_mask: u64 = 0;
            let mut p_count = 0usize;
            for (idx, eff) in entries {
                if eff == min_eff {
                    e_mask |= 1u64 << idx;
                    e_count += 1;
                } else {
                    p_mask |= 1u64 << idx;
                    p_count += 1;
                }
            }

            if e_mask == 0 || p_mask == 0 {
                return None;
            }

            Some(CpuTopologyInfo {
                logical_processor_count: total,
                is_hybrid: true,
                background_affinity_mask: e_mask as usize,
                game_affinity_mask: p_mask as usize,
                topology_summary: format!(
                    "Гибридный CPU ({} P-потоков, {} E-потоков)",
                    p_count, e_count
                ),
            })
        }
    }
}

pub fn parse_affinity_mask(spec: &str, max_cores: usize) -> Option<usize> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return None;
    }
    let limit = max_cores.clamp(1, 64);
    let valid_bits: u64 = if limit == 64 {
        u64::MAX
    } else {
        (1u64 << limit) - 1
    };

    if trimmed.starts_with("0x") || trimmed.starts_with("0X") {
        let raw = u64::from_str_radix(&trimmed[2..], 16).ok()?;
        let masked = raw & valid_bits;
        return if masked != 0 {
            Some(masked as usize)
        } else {
            None
        };
    }

    let mut mask: u64 = 0;
    for part in trimmed.split(',') {
        let token = part.trim();
        if token.is_empty() {
            continue;
        }
        if let Some((start_s, end_s)) = token.split_once('-') {
            let start: usize = start_s.trim().parse().ok()?;
            let end: usize = end_s.trim().parse().ok()?;
            if start > end {
                return None;
            }
            for idx in start..=end {
                if idx < limit {
                    mask |= 1u64 << idx;
                }
            }
        } else {
            let idx: usize = token.parse().ok()?;
            if idx < limit {
                mask |= 1u64 << idx;
            }
        }
    }

    if mask != 0 {
        Some(mask as usize)
    } else {
        None
    }
}
