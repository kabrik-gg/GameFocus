use std::ffi::c_void;

use serde::{Deserialize, Serialize};
use windows_sys::Win32::System::SystemInformation::{GetSystemInfo, SYSTEM_INFO};

use crate::native::win32::{
    get_logical_processor_information_ex_raw, get_system_cpu_set_information_raw, load_proc,
    load_system_dll, RELATION_CACHE,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum CpuTopologyKind {
    #[default]
    Standard,
    IntelHybrid,
    AmdVcacheCcd,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CpuSetEntry {
    pub id: u32,
    pub group: u16,
    pub logical_processor_index: u8,
    pub last_level_cache_index: u8,
    pub efficiency_class: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct L3CacheDomain {
    pub cache_size_bytes: u32,
    pub group_masks: Vec<(u16, u64)>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CpuTopologyInfo {
    pub logical_processor_count: usize,
    pub kind: CpuTopologyKind,
    pub is_hybrid: bool,
    pub is_vcache_ccd: bool,
    pub background_cpu_set_ids: Vec<u32>,
    pub game_cpu_set_ids: Vec<u32>,
    pub background_affinity_mask: usize,
    pub game_affinity_mask: usize,
    pub topology_summary: String,
}

impl Default for CpuTopologyInfo {
    fn default() -> Self {
        let count = logical_processor_count();
        Self {
            logical_processor_count: count,
            kind: CpuTopologyKind::Standard,
            is_hybrid: false,
            is_vcache_ccd: false,
            background_cpu_set_ids: Vec::new(),
            game_cpu_set_ids: Vec::new(),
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
            const ALL_PROCESSOR_GROUPS: u16 = 0xFFFF;
            let k32 = load_system_dll("kernel32.dll");
            if let Some(get_active) =
                load_proc::<unsafe extern "system" fn(u16) -> u32>(k32, b"GetActiveProcessorCount\0")
            {
                let count = get_active(ALL_PROCESSOR_GROUPS) as usize;
                if count > 0 {
                    return count;
                }
            }
            let mut info: SYSTEM_INFO = std::mem::zeroed();
            GetSystemInfo(&mut info);
            (info.dwNumberOfProcessors as usize).max(1)
        })
}

pub fn parse_system_cpu_set_information(buf: &[u8]) -> Vec<CpuSetEntry> {
    let mut entries = Vec::new();
    let mut offset = 0usize;
    while offset + 20 <= buf.len() {
        let Ok(size_bytes) = buf[offset..offset + 4].try_into() else {
            break;
        };
        let size = u32::from_le_bytes(size_bytes) as usize;
        if size < 20 || offset + size > buf.len() {
            break;
        }
        let Ok(typ_bytes) = buf[offset + 4..offset + 8].try_into() else {
            break;
        };
        let typ = i32::from_le_bytes(typ_bytes);
        if typ == 0 {
            let Ok(id_bytes) = buf[offset + 8..offset + 12].try_into() else {
                break;
            };
            let Ok(grp_bytes) = buf[offset + 12..offset + 14].try_into() else {
                break;
            };
            entries.push(CpuSetEntry {
                id: u32::from_le_bytes(id_bytes),
                group: u16::from_le_bytes(grp_bytes),
                logical_processor_index: buf[offset + 14],
                last_level_cache_index: buf[offset + 16],
                efficiency_class: buf[offset + 18],
            });
        }
        offset += size;
    }
    entries
}

pub fn parse_l3_cache_domains(buf: &[u8]) -> Vec<L3CacheDomain> {
    let mut domains = Vec::new();
    let mut offset = 0usize;
    while offset + 56 <= buf.len() {
        let Ok(rel_bytes) = buf[offset..offset + 4].try_into() else {
            break;
        };
        let relationship = i32::from_le_bytes(rel_bytes);
        let Ok(size_bytes) = buf[offset + 4..offset + 8].try_into() else {
            break;
        };
        let size = u32::from_le_bytes(size_bytes) as usize;
        if size < 56 || offset + size > buf.len() {
            break;
        }
        if relationship == RELATION_CACHE {
            let level = buf[offset + 8];
            let Ok(cache_bytes) = buf[offset + 12..offset + 16].try_into() else {
                break;
            };
            let cache_size_bytes = u32::from_le_bytes(cache_bytes);
            let Ok(gc_bytes) = buf[offset + 38..offset + 40].try_into() else {
                break;
            };
            let raw_group_count = u16::from_le_bytes(gc_bytes);
            let group_count = if raw_group_count == 0 {
                1usize
            } else {
                raw_group_count as usize
            };
            if level == 3 && cache_size_bytes > 0 {
                let mut group_masks = Vec::new();
                for g_idx in 0..group_count {
                    let g_off = offset + 40 + g_idx * 16;
                    if g_off + 16 > offset + size {
                        break;
                    }
                    let Ok(mask_bytes) = buf[g_off..g_off + 8].try_into() else {
                        break;
                    };
                    let Ok(grp_bytes) = buf[g_off + 8..g_off + 10].try_into() else {
                        break;
                    };
                    let mask = u64::from_le_bytes(mask_bytes);
                    let group = u16::from_le_bytes(grp_bytes);
                    if mask != 0 {
                        group_masks.push((group, mask));
                    }
                }
                if !group_masks.is_empty() {
                    domains.push(L3CacheDomain {
                        cache_size_bytes,
                        group_masks,
                    });
                }
            }
        }
        offset += size;
    }
    domains
}

fn group0_mask(entries: &[&CpuSetEntry]) -> usize {
    let mut mask = 0u64;
    for entry in entries {
        if entry.group == 0 && entry.logical_processor_index < 64 {
            mask |= 1u64 << entry.logical_processor_index;
        }
    }
    mask as usize
}

pub fn classify_topology(
    logical_count: usize,
    cpu_sets: &[CpuSetEntry],
    l3_domains: &[L3CacheDomain],
) -> CpuTopologyInfo {
    if logical_count <= 2 || cpu_sets.is_empty() {
        return CpuTopologyInfo {
            logical_processor_count: logical_count,
            kind: CpuTopologyKind::Standard,
            is_hybrid: false,
            is_vcache_ccd: false,
            background_cpu_set_ids: Vec::new(),
            game_cpu_set_ids: Vec::new(),
            background_affinity_mask: 0,
            game_affinity_mask: 0,
            topology_summary: format!("Потоков: {}", logical_count),
        };
    }

    // 1. AMD 3D V-Cache dual-CCD detection via asymmetric L3 cache domains (e.g. 96 MB vs 32 MB).
    if l3_domains.len() >= 2 {
        let mut matched: Vec<(&CpuSetEntry, u32)> = Vec::with_capacity(cpu_sets.len());
        for entry in cpu_sets {
            if let Some(domain) = l3_domains.iter().find(|d| {
                d.group_masks.iter().any(|&(g, m)| {
                    g == entry.group
                        && entry.logical_processor_index < 64
                        && (m & (1u64 << entry.logical_processor_index)) != 0
                })
            }) {
                matched.push((entry, domain.cache_size_bytes));
            }
        }
        if matched.len() == cpu_sets.len() {
            let min_l3 = matched.iter().map(|(_, s)| *s).min().unwrap_or(0);
            let max_l3 = matched.iter().map(|(_, s)| *s).max().unwrap_or(0);
            if min_l3 > 0 && max_l3 > min_l3 && (max_l3 as u64) * 10 >= (min_l3 as u64) * 15 {
                let mut bg_entries = Vec::new();
                let mut game_entries = Vec::new();
                for (entry, l3_size) in matched {
                    if l3_size < max_l3 {
                        bg_entries.push(entry);
                    } else {
                        game_entries.push(entry);
                    }
                }
                if !bg_entries.is_empty() && !game_entries.is_empty() {
                    let max_mb = ((max_l3 as f64) / (1024.0 * 1024.0)).round() as u32;
                    let min_mb = ((min_l3 as f64) / (1024.0 * 1024.0)).round() as u32;
                    return CpuTopologyInfo {
                        logical_processor_count: logical_count,
                        kind: CpuTopologyKind::AmdVcacheCcd,
                        is_hybrid: false,
                        is_vcache_ccd: true,
                        background_cpu_set_ids: bg_entries.iter().map(|e| e.id).collect(),
                        game_cpu_set_ids: game_entries.iter().map(|e| e.id).collect(),
                        background_affinity_mask: group0_mask(&bg_entries),
                        game_affinity_mask: group0_mask(&game_entries),
                        topology_summary: format!(
                            "AMD 3D V-Cache CCD (кэш-CCD {} МБ: {} пот., фон-CCD {} МБ: {} пот.)",
                            max_mb,
                            game_entries.len(),
                            min_mb,
                            bg_entries.len()
                        ),
                    };
                }
            }
        }
    }

    // 2. Intel Hybrid (P-cores vs E-cores via EfficiencyClass).
    let min_eff = cpu_sets.iter().map(|e| e.efficiency_class).min().unwrap_or(0);
    let max_eff = cpu_sets.iter().map(|e| e.efficiency_class).max().unwrap_or(0);
    if max_eff > min_eff {
        let mut bg_entries = Vec::new();
        let mut game_entries = Vec::new();
        for entry in cpu_sets {
            if entry.efficiency_class < max_eff {
                bg_entries.push(entry);
            } else {
                game_entries.push(entry);
            }
        }
        if !bg_entries.is_empty() && !game_entries.is_empty() {
            return CpuTopologyInfo {
                logical_processor_count: logical_count,
                kind: CpuTopologyKind::IntelHybrid,
                is_hybrid: true,
                is_vcache_ccd: false,
                background_cpu_set_ids: bg_entries.iter().map(|e| e.id).collect(),
                game_cpu_set_ids: game_entries.iter().map(|e| e.id).collect(),
                background_affinity_mask: group0_mask(&bg_entries),
                game_affinity_mask: group0_mask(&game_entries),
                topology_summary: format!(
                    "Гибридный CPU ({} P-потоков, {} E-потоков)",
                    game_entries.len(),
                    bg_entries.len()
                ),
            };
        }
    }

    // 3. Fallback for symmetric CPUs: soft CPU Sets on the upper half of threads for background work.
    let mut sorted: Vec<&CpuSetEntry> = cpu_sets.iter().collect();
    sorted.sort_by_key(|e| (e.group, e.logical_processor_index, e.id));
    let bg_count = (sorted.len() / 2).max(2).min(sorted.len());
    let start_idx = sorted.len() - bg_count;
    let bg_entries = &sorted[start_idx..];

    CpuTopologyInfo {
        logical_processor_count: logical_count,
        kind: CpuTopologyKind::Standard,
        is_hybrid: false,
        is_vcache_ccd: false,
        background_cpu_set_ids: bg_entries.iter().map(|e| e.id).collect(),
        game_cpu_set_ids: Vec::new(),
        background_affinity_mask: group0_mask(bg_entries),
        game_affinity_mask: 0,
        topology_summary: format!(
            "Потоков: {} (последние {} для фона через CPU Sets)",
            logical_count, bg_count
        ),
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct CpuTopologyService;

impl CpuTopologyService {
    pub fn detect(&self) -> CpuTopologyInfo {
        let total = logical_processor_count();
        if total <= 2 {
            return CpuTopologyInfo {
                logical_processor_count: total,
                topology_summary: format!("Потоков: {}", total),
                ..Default::default()
            };
        }

        let cpu_sets = Self::query_cpu_sets();
        let l3_domains = Self::query_l3_cache_domains();
        classify_topology(total, &cpu_sets, &l3_domains)
    }

    fn query_cpu_sets() -> Vec<CpuSetEntry> {
        unsafe {
            let mut needed: u32 = 0;
            get_system_cpu_set_information_raw(std::ptr::null_mut(), 0, &mut needed);
            if needed == 0 {
                return Vec::new();
            }
            let mut buf = vec![0u8; needed as usize];
            let mut returned: u32 = 0;
            if !get_system_cpu_set_information_raw(
                buf.as_mut_ptr() as *mut c_void,
                needed,
                &mut returned,
            ) {
                return Vec::new();
            }
            let len = (returned as usize).min(buf.len());
            parse_system_cpu_set_information(&buf[..len])
        }
    }

    fn query_l3_cache_domains() -> Vec<L3CacheDomain> {
        unsafe {
            let mut needed: u32 = 0;
            get_logical_processor_information_ex_raw(
                RELATION_CACHE,
                std::ptr::null_mut(),
                &mut needed,
            );
            if needed == 0 {
                return Vec::new();
            }
            let mut buf = vec![0u8; needed as usize];
            let mut actual = needed;
            if !get_logical_processor_information_ex_raw(
                RELATION_CACHE,
                buf.as_mut_ptr() as *mut c_void,
                &mut actual,
            ) {
                return Vec::new();
            }
            let len = (actual as usize).min(buf.len());
            parse_l3_cache_domains(&buf[..len])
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
