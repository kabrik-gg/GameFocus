use std::collections::HashSet;
use std::ffi::c_void;

use windows_sys::core::GUID;
use windows_sys::Win32::Foundation::{RPC_E_CHANGED_MODE, S_FALSE, S_OK};
use windows_sys::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL,
};

const CLSID_MM_DEVICE_ENUMERATOR: GUID = GUID {
    data1: 0xBCDE0395,
    data2: 0xE52F,
    data3: 0x467C,
    data4: [0x8E, 0x3D, 0xC4, 0x57, 0x92, 0x91, 0x69, 0x2E],
};

const IID_IMM_DEVICE_ENUMERATOR: GUID = GUID {
    data1: 0xA95664D2,
    data2: 0x9614,
    data3: 0x4F35,
    data4: [0xA7, 0x46, 0xDE, 0x8D, 0xB6, 0x36, 0x17, 0xE6],
};

const IID_IAUDIO_SESSION_MANAGER2: GUID = GUID {
    data1: 0x77AA99A0,
    data2: 0x1BD6,
    data3: 0x484F,
    data4: [0x8B, 0xC7, 0x2C, 0x65, 0x4C, 0x9A, 0x9B, 0x6F],
};

const IID_IAUDIO_SESSION_CONTROL2: GUID = GUID {
    data1: 0xBFB7FF88,
    data2: 0x7239,
    data3: 0x4FC9,
    data4: [0x8F, 0xA2, 0x07, 0xC9, 0x50, 0xBE, 0x9C, 0x6D],
};

const IID_ISIMPLE_AUDIO_VOLUME: GUID = GUID {
    data1: 0x87CE5498,
    data2: 0x68D6,
    data3: 0x44E5,
    data4: [0x92, 0x15, 0x6D, 0xA4, 0x7E, 0xF8, 0x83, 0xD8],
};

const E_RENDER: i32 = 0;
const E_CAPTURE: i32 = 1;
const E_MULTIMEDIA: i32 = 1;
const DEVICE_STATE_ACTIVE: u32 = 0x0000_0001;
const AUDIO_SESSION_STATE_ACTIVE: i32 = 1;

#[derive(Debug, Clone, Default)]
pub struct ActiveAudioSnapshot {
    pub render_pids: HashSet<u32>,
    pub capture_pids: HashSet<u32>,
}

impl ActiveAudioSnapshot {
    pub fn all_pids(&self) -> HashSet<u32> {
        let mut out = self.render_pids.clone();
        out.extend(self.capture_pids.iter().copied());
        out
    }
}

#[repr(C)]
struct ComObject {
    vtable: *const *const c_void,
}

unsafe fn release(obj: *mut c_void) {
    if obj.is_null() {
        return;
    }
    let vtbl = (*(obj as *const ComObject)).vtable;
    let rel: unsafe extern "system" fn(*mut c_void) -> u32 = std::mem::transmute(*vtbl.add(2));
    let _ = rel(obj);
}

unsafe fn query_interface(obj: *mut c_void, iid: &GUID) -> *mut c_void {
    if obj.is_null() {
        return std::ptr::null_mut();
    }
    let vtbl = (*(obj as *const ComObject)).vtable;
    let qi: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> i32 =
        std::mem::transmute(*vtbl.add(0));
    let mut out: *mut c_void = std::ptr::null_mut();
    if qi(obj, iid as *const GUID, &mut out) == 0 {
        out
    } else {
        std::ptr::null_mut()
    }
}

unsafe fn collect_device_active_pids(device: *mut c_void, is_render: bool, out: &mut HashSet<u32>) {
    if device.is_null() {
        return;
    }
    // IMMDevice::Activate is vtable index 3
    let mut manager: *mut c_void = std::ptr::null_mut();
    let activate: unsafe extern "system" fn(
        *mut c_void,
        *const GUID,
        u32,
        *mut c_void,
        *mut *mut c_void,
    ) -> i32 = std::mem::transmute(*(*(device as *const ComObject)).vtable.add(3));
    if activate(
        device,
        &IID_IAUDIO_SESSION_MANAGER2,
        CLSCTX_ALL,
        std::ptr::null_mut(),
        &mut manager,
    ) != 0
        || manager.is_null()
    {
        return;
    }

    // IAudioSessionManager2::GetSessionEnumerator is vtable index 5
    let mut session_enum: *mut c_void = std::ptr::null_mut();
    let get_enum: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> i32 =
        std::mem::transmute(*(*(manager as *const ComObject)).vtable.add(5));
    if get_enum(manager, &mut session_enum) == 0 && !session_enum.is_null() {
        // IAudioSessionEnumerator: GetCount = 3, GetSession = 4
        let get_count: unsafe extern "system" fn(*mut c_void, *mut i32) -> i32 =
            std::mem::transmute(*(*(session_enum as *const ComObject)).vtable.add(3));
        let get_session: unsafe extern "system" fn(*mut c_void, i32, *mut *mut c_void) -> i32 =
            std::mem::transmute(*(*(session_enum as *const ComObject)).vtable.add(4));

        let mut count: i32 = 0;
        if get_count(session_enum, &mut count) == 0 && count > 0 {
            for i in 0..count {
                let mut ctrl: *mut c_void = std::ptr::null_mut();
                if get_session(session_enum, i, &mut ctrl) == 0 && !ctrl.is_null() {
                    // IAudioSessionControl::GetState is vtable index 3
                    let mut state: i32 = 0;
                    let get_state: unsafe extern "system" fn(*mut c_void, *mut i32) -> i32 =
                        std::mem::transmute(*(*(ctrl as *const ComObject)).vtable.add(3));
                    if get_state(ctrl, &mut state) == 0 && state == AUDIO_SESSION_STATE_ACTIVE {
                        let ctrl2 = query_interface(ctrl, &IID_IAUDIO_SESSION_CONTROL2);
                        if !ctrl2.is_null() {
                            // IAudioSessionControl2::IsSystemSoundsSession is vtable index 15 (S_OK == 0 means system sounds)
                            let is_sys_sounds: unsafe extern "system" fn(*mut c_void) -> i32 =
                                std::mem::transmute(*(*(ctrl2 as *const ComObject)).vtable.add(15));
                            if is_sys_sounds(ctrl2) != S_OK {
                                // IAudioSessionControl2::GetProcessId is vtable index 14
                                let get_pid: unsafe extern "system" fn(
                                    *mut c_void,
                                    *mut u32,
                                ) -> i32 = std::mem::transmute(
                                    *(*(ctrl2 as *const ComObject)).vtable.add(14),
                                );
                                let mut pid: u32 = 0;
                                if get_pid(ctrl2, &mut pid) == 0 && pid > 4 {
                                    let mut audible = true;
                                    if is_render {
                                        let vol = query_interface(ctrl, &IID_ISIMPLE_AUDIO_VOLUME);
                                        if !vol.is_null() {
                                            let get_master_vol: unsafe extern "system" fn(
                                                *mut c_void,
                                                *mut f32,
                                            ) -> i32 = std::mem::transmute(
                                                *(*(vol as *const ComObject)).vtable.add(4),
                                            );
                                            let get_mute: unsafe extern "system" fn(
                                                *mut c_void,
                                                *mut i32,
                                            ) -> i32 = std::mem::transmute(
                                                *(*(vol as *const ComObject)).vtable.add(6),
                                            );
                                            let mut muted: i32 = 0;
                                            let mut level: f32 = 1.0;
                                            let ok_mute = get_mute(vol, &mut muted) == 0;
                                            let ok_vol = get_master_vol(vol, &mut level) == 0;
                                            if (ok_mute && muted != 0)
                                                || (ok_vol && level <= 0.001)
                                            {
                                                audible = false;
                                            }
                                            release(vol);
                                        }
                                    }
                                    if audible {
                                        out.insert(pid);
                                    }
                                }
                            }
                            release(ctrl2);
                        }
                    }
                    release(ctrl);
                }
            }
        }
        release(session_enum);
    }
    release(manager);
}

unsafe fn collect_flow_active_pids(
    enumerator: *mut c_void,
    data_flow: i32,
    is_render: bool,
    out: &mut HashSet<u32>,
) -> bool {
    // IMMDeviceEnumerator::EnumAudioEndpoints is vtable index 3
    let mut collection: *mut c_void = std::ptr::null_mut();
    let enum_endpoints: unsafe extern "system" fn(
        *mut c_void,
        i32,
        u32,
        *mut *mut c_void,
    ) -> i32 = std::mem::transmute(*(*(enumerator as *const ComObject)).vtable.add(3));
    if enum_endpoints(enumerator, data_flow, DEVICE_STATE_ACTIVE, &mut collection) != 0
        || collection.is_null()
    {
        return false;
    }

    // IMMDeviceCollection: GetCount = 3, Item = 4
    let get_count: unsafe extern "system" fn(*mut c_void, *mut u32) -> i32 =
        std::mem::transmute(*(*(collection as *const ComObject)).vtable.add(3));
    let get_item: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> i32 =
        std::mem::transmute(*(*(collection as *const ComObject)).vtable.add(4));

    let mut count: u32 = 0;
    if get_count(collection, &mut count) == 0 {
        for idx in 0..count {
            let mut device: *mut c_void = std::ptr::null_mut();
            if get_item(collection, idx, &mut device) == 0 && !device.is_null() {
                collect_device_active_pids(device, is_render, out);
                release(device);
            }
        }
    }
    release(collection);
    true
}

const COINIT_MULTITHREADED: u32 = 0x0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ComInitState {
    Uninit,
    Owned,
    External,
    Failed,
}

struct ThreadComInit(std::cell::Cell<ComInitState>);

impl ThreadComInit {
    fn ensure() -> bool {
        thread_local! {
            static COM_INIT: ThreadComInit = const {
                ThreadComInit(std::cell::Cell::new(ComInitState::Uninit))
            };
        }
        COM_INIT.with(|init| match init.0.get() {
            ComInitState::Owned | ComInitState::External => true,
            ComInitState::Uninit | ComInitState::Failed => {
                let hr = unsafe { CoInitializeEx(std::ptr::null(), COINIT_MULTITHREADED) };
                if hr == S_OK || hr == S_FALSE {
                    init.0.set(ComInitState::Owned);
                    true
                } else if hr == RPC_E_CHANGED_MODE {
                    init.0.set(ComInitState::External);
                    true
                } else {
                    init.0.set(ComInitState::Failed);
                    false
                }
            }
        })
    }
}

impl Drop for ThreadComInit {
    fn drop(&mut self) {
        if self.0.get() == ComInitState::Owned {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

pub fn get_active_audio_sessions() -> ActiveAudioSnapshot {
    let mut snapshot = ActiveAudioSnapshot::default();
    if !ThreadComInit::ensure() {
        return snapshot;
    }

    unsafe {
        let mut enumerator: *mut c_void = std::ptr::null_mut();
        let hr = CoCreateInstance(
            &CLSID_MM_DEVICE_ENUMERATOR,
            std::ptr::null_mut(),
            CLSCTX_ALL,
            &IID_IMM_DEVICE_ENUMERATOR,
            &mut enumerator,
        );
        if hr != 0 || enumerator.is_null() {
            return snapshot;
        }

        if !collect_flow_active_pids(enumerator, E_RENDER, true, &mut snapshot.render_pids) {
            // Fallback to default multimedia render endpoint
            let mut device: *mut c_void = std::ptr::null_mut();
            let get_default: unsafe extern "system" fn(
                *mut c_void,
                i32,
                i32,
                *mut *mut c_void,
            ) -> i32 =
                std::mem::transmute(*(*(enumerator as *const ComObject)).vtable.add(4));
            if get_default(enumerator, E_RENDER, E_MULTIMEDIA, &mut device) == 0
                && !device.is_null()
            {
                collect_device_active_pids(device, true, &mut snapshot.render_pids);
                release(device);
            }
        }

        let _ = collect_flow_active_pids(enumerator, E_CAPTURE, false, &mut snapshot.capture_pids);

        release(enumerator);
    }

    snapshot
}

pub fn get_active_audio_process_ids() -> HashSet<u32> {
    get_active_audio_sessions().all_pids()
}
