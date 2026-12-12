use serde::Serialize;

use crate::native::win32::{
    power_enumerate_scheme, power_get_active_scheme, power_read_friendly_name,
    power_set_active_scheme, GuidRaw,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PowerPlanInfo {
    pub guid_string: String,
    pub name: String,
    pub is_active: bool,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct PowerPlanService;

impl PowerPlanService {
    pub fn get_active_plan(&self) -> Option<String> {
        unsafe { power_get_active_scheme().map(|g| g.format_hyphenated()) }
    }

    pub fn set_active_plan(&self, guid_str: &str) -> bool {
        let Some(guid) = GuidRaw::parse(guid_str) else {
            return false;
        };
        unsafe { power_set_active_scheme(&guid) }
    }

    pub fn get_available_plans(&self) -> Vec<PowerPlanInfo> {
        let mut list = Vec::new();
        let active = self.get_active_plan();
        let mut index = 0u32;

        unsafe {
            while let Some(guid) = power_enumerate_scheme(index) {
                let guid_str = guid.format_hyphenated();
                let name = power_read_friendly_name(&guid).unwrap_or_else(|| guid_str.clone());
                let is_active = active
                    .as_deref()
                    .is_some_and(|a| a.eq_ignore_ascii_case(&guid_str));
                list.push(PowerPlanInfo {
                    guid_string: guid_str,
                    name,
                    is_active,
                });
                index += 1;
            }
        }

        list
    }
}
