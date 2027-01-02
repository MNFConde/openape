//! Windows 侧的 `zlgcan.dll` 动态绑定。
//!
//! 运行时再加载 DLL，而不是在链接期写死 `zlgcan.lib`：这样无硬件的 Windows
//! 单测也能编译运行，且 DLL 缺失时会得到带下一步的故障。厂商库 ABI 仍只在本
//! 文件里出现；上层只认 [`crate::driver::Driver`]。

#![allow(unsafe_code)]

use std::ffi::c_void;
use std::fmt;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::sync::Arc;

use openape_diag::Fault;

use crate::ZlgConfig;
use crate::driver::{Driver, dll_load_fault, dll_symbol_fault};
use crate::wire::WireFrame;

type RawHandle = *mut c_void;
type OpenDeviceFn = unsafe extern "system" fn(u32, u32, u32) -> RawHandle;
type CloseDeviceFn = unsafe extern "system" fn(RawHandle) -> u32;
type InitCanFn = unsafe extern "system" fn(RawHandle, u32, *mut InitConfig) -> RawHandle;
type StartCanFn = unsafe extern "system" fn(RawHandle) -> u32;
type TransmitFn = unsafe extern "system" fn(RawHandle, *const TransmitData, u32) -> u32;
type ReceiveFn = unsafe extern "system" fn(RawHandle, *mut ReceiveData, u32, i32) -> u32;

type SetValueFn = unsafe extern "system" fn(RawHandle, *const u8, *const u8) -> u32;

// 这里只构造 CAN-FD 分支。经典 CAN 使用另一套初始化和收发结构。
#[repr(C)]
#[derive(Default)]
struct InitConfig {
    can_type: u32,
    acc_code: u32,
    acc_mask: u32,
    abit_timing: u32,
    dbit_timing: u32,
    brp: u32,
    filter: u8,
    mode: u8,
    pad: u16,
    reserved: u32,
}
const _: () = {
    assert!(std::mem::size_of::<InitConfig>() == 32);
    assert!(std::mem::size_of::<TransmitData>() == 76);
    assert!(std::mem::size_of::<ReceiveData>() == 80);
};

/// 一帧的厂商表示。字段布局取自厂商头文件 `canfd_frame`。
#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct CanFdFrame {
    can_id: u32,
    len: u8,
    flags: u8,
    __res0: u8,
    __res1: u8,
    data: [u8; 64],
}

impl Default for CanFdFrame {
    fn default() -> Self {
        Self {
            can_id: 0,
            len: 0,
            flags: 0,
            __res0: 0,
            __res1: 0,
            data: [0; 64],
        }
    }
}

impl From<&WireFrame> for CanFdFrame {
    fn from(frame: &WireFrame) -> Self {
        Self {
            can_id: frame.can_id,
            len: frame.len,
            flags: 0,
            __res0: 0,
            __res1: 0,
            data: frame.data,
        }
    }
}

impl From<CanFdFrame> for WireFrame {
    fn from(frame: CanFdFrame) -> Self {
        Self {
            can_id: frame.can_id,
            len: frame.len,
            data: frame.data,
        }
    }
}

/// `ZCAN_TransmitFD_Data`。
#[repr(C)]
struct TransmitData {
    frame: CanFdFrame,
    transmit_type: u32,
}

/// `ZCAN_ReceiveFD_Data`。
#[repr(C)]
struct ReceiveData {
    frame: CanFdFrame,
    timestamp: u64,
}

#[allow(non_snake_case)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryW(file_name: *const u16) -> RawHandle;
    fn GetProcAddress(module: RawHandle, name: *const u8) -> *mut c_void;
    fn FreeLibrary(module: RawHandle) -> i32;
}

struct DllApi {
    module: RawHandle,
    open_device: OpenDeviceFn,
    close_device: CloseDeviceFn,
    init_can: InitCanFn,
    set_value: SetValueFn,
    start_can: StartCanFn,
    transmit: TransmitFn,
    receive: ReceiveFn,
}

impl fmt::Debug for DllApi {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("DllApi")
            .field("module", &self.module)
            .finish_non_exhaustive()
    }
}

// 函数指针本身不携带可变状态；同一 Device 的收发由 `driver::Device::io` 串行。
unsafe impl Send for DllApi {}
unsafe impl Sync for DllApi {}

impl Drop for DllApi {
    fn drop(&mut self) {
        // SAFETY: module 来自成功的 LoadLibraryW，且这里只释放一次。
        unsafe {
            FreeLibrary(self.module);
        }
    }
}

/// 仅加载程序目录里的 `zlgcan.dll`。
pub(crate) fn load_driver(channel_name: &str) -> Result<Arc<dyn Driver>, Fault> {
    let exe = std::env::current_exe()
        .map_err(|e| dll_load_fault(channel_name, Path::new("zlgcan.dll"), &e.to_string()))?;
    load_from(channel_name, &exe.with_file_name("zlgcan.dll"))
}

fn load_from(channel_name: &str, dll: &Path) -> Result<Arc<dyn Driver>, Fault> {
    let wide: Vec<u16> = dll
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // SAFETY: wide 以 NUL 结尾且在调用期间有效。
    let module = unsafe { LoadLibraryW(wide.as_ptr()) };
    if module.is_null() {
        let detail = std::io::Error::last_os_error().to_string();
        return Err(dll_load_fault(channel_name, dll, &detail));
    }

    macro_rules! symbol {
        ($name:literal, $ty:ty) => {{
            // SAFETY: module 有效；名称是静态 NUL 结尾的 C 字符串。
            let raw = unsafe { GetProcAddress(module, concat!($name, "\0").as_ptr()) };
            if raw.is_null() {
                // SAFETY: symbol 失败路径尚未构造 DllApi，需要在这里释放模块。
                unsafe {
                    FreeLibrary(module);
                }
                return Err(dll_symbol_fault(channel_name, dll, $name));
            }
            // SAFETY: Windows API 指针来自 GetProcAddress，且此处目标类型与调用约定固定。
            unsafe { std::mem::transmute::<*mut c_void, $ty>(raw) }
        }};
    }

    let open_device: OpenDeviceFn = symbol!("ZCAN_OpenDevice", OpenDeviceFn);
    let close_device: CloseDeviceFn = symbol!("ZCAN_CloseDevice", CloseDeviceFn);
    let set_value = symbol!("ZCAN_SetValue", SetValueFn);
    let init_can: InitCanFn = symbol!("ZCAN_InitCAN", InitCanFn);
    let start_can: StartCanFn = symbol!("ZCAN_StartCAN", StartCanFn);
    let transmit: TransmitFn = symbol!("ZCAN_TransmitFD", TransmitFn);
    let receive: ReceiveFn = symbol!("ZCAN_ReceiveFD", ReceiveFn);
    Ok(Arc::new(DllApi {
        module,
        open_device,
        close_device,
        init_can,
        set_value,
        start_can,
        transmit,
        receive,
    }))
}

impl Driver for DllApi {
    fn open_device(&self, device_type: u32, device_index: u32) -> usize {
        let function = self.open_device;
        // SAFETY: 函数指针由 GetProcAddress 得到，参数与厂商声明一致。
        let handle = unsafe { function(device_type, device_index, 0) };
        handle as usize
    }

    fn close_device(&self, device: usize) -> u32 {
        let function = self.close_device;
        // SAFETY: device 句柄来自成功的 ZCAN_OpenDevice。
        unsafe { function(device as RawHandle) }
    }

    fn init_channel(&self, device: usize, channel_index: u32, config: &ZlgConfig) -> usize {
        if !config.can_fd() {
            return 0;
        }
        for (key, rate) in [
            ("canfd_abit_baud_rate", config.nominal_bitrate),
            ("canfd_dbit_baud_rate", config.data_bitrate),
        ] {
            let path = format!("{channel_index}/{key}\0");
            let value = format!("{rate}\0");
            // SAFETY: 两个字符串在调用期间有效，结尾有 NUL。
            if unsafe { (self.set_value)(device as RawHandle, path.as_ptr(), value.as_ptr()) } != 1
            {
                return 0;
            }
        }
        let mut init = InitConfig {
            can_type: 1,
            ..Default::default()
        };
        let function = self.init_can;
        // SAFETY: device 有效，init 在调用期间有效且布局按厂商头文件。
        let handle = unsafe { function(device as RawHandle, channel_index, &mut init) };
        handle as usize
    }

    fn start_channel(&self, channel: usize) -> u32 {
        let function = self.start_can;
        // SAFETY: channel 句柄来自成功的 ZCAN_InitCAN。
        unsafe { function(channel as RawHandle) }
    }

    fn transmit(&self, channel: usize, frame: &WireFrame) -> u32 {
        let transmit = TransmitData {
            frame: frame.into(),
            transmit_type: 0,
        };
        let function = self.transmit;
        // SAFETY: channel 有效，transmit 在调用期间有效且布局按厂商头文件。
        unsafe { function(channel as RawHandle, &transmit, 1) }
    }

    fn receive(&self, channel: usize, wait_ms: i32) -> Option<WireFrame> {
        let mut received = ReceiveData {
            frame: CanFdFrame::default(),
            timestamp: 0,
        };
        let function = self.receive;
        // SAFETY: channel 有效，received 在调用期间有效且布局按厂商头文件。
        let count = unsafe { function(channel as RawHandle, &mut received, 1, wait_ms) };
        (count == 1).then(|| received.frame.into())
    }
}

#[cfg(test)]
mod tests {
    use openape_diag::Domain;

    use super::*;

    #[test]
    fn a_missing_dll_is_a_clear_fault() {
        let path =
            std::env::temp_dir().join(format!("openape-missing-zlgcan-{}.dll", std::process::id()));
        let Err(fault) = load_from("zlg:0", &path) else {
            panic!("临时路径没有这个 DLL");
        };
        assert_eq!(fault.code().domain(), Domain::Bus);
        assert!(fault.message().contains("加载"), "{fault}");
        assert!(
            fault.hint().is_some_and(|hint| hint.contains("zlgcan.dll")),
            "{fault}"
        );
    }
}
