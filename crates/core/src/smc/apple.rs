//! The real SMC: AppleSMC's user client over IOKit, struct method 2 with an 80-byte request.
//! Reads need no privileges; writes need root. IOKit also tells whether the Mac is only awake in
//! the dark ([`dark_wake`]). It is not linked anywhere else: a demo build is without it.
#![allow(unsafe_code)]

use std::ffi::{CString, c_char, c_void};
use std::sync::OnceLock;

use super::{Key, KeyInfo, SmcError, SmcIo};

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Vers {
    major: u8,
    minor: u8,
    build: u8,
    reserved: u8,
    release: u16,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct PLimit {
    version: u16,
    length: u16,
    cpu: u32,
    gpu: u32,
    mem: u32,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct RawKeyInfo {
    data_size: u32,
    data_type: u32,
    data_attributes: u8,
}

/// The request and answer of AppleSMC's struct method (the C `SMCKeyData_t`).
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct KeyData {
    key: u32,
    vers: Vers,
    p_limit: PLimit,
    key_info: RawKeyInfo,
    result: u8,
    status: u8,
    data8: u8,
    data32: u32,
    bytes: [u8; 32],
}

const _: () = assert!(std::mem::size_of::<KeyData>() == 80);

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOServiceMatching(name: *const c_char) -> *mut c_void;
    fn IOServiceGetMatchingService(main_port: u32, matching: *mut c_void) -> u32;
    fn IOServiceOpen(service: u32, owning_task: u32, typ: u32, connect: *mut u32) -> i32;
    fn IOServiceClose(connect: u32) -> i32;
    fn IOObjectRelease(obj: u32) -> i32;
    fn IOConnectCallStructMethod(
        conn: u32,
        selector: u32,
        input: *const c_void,
        input_cnt: usize,
        output: *mut c_void,
        output_cnt: *mut usize,
    ) -> i32;
    fn IORegistryEntryGetProperty(entry: u32, name: *const c_char, value: *mut u8, size: *mut u32) -> i32;
}

unsafe extern "C" {
    static mach_task_self_: u32;
}

const SELECTOR: u32 = 2;
const CMD_READ: u8 = 5;
const CMD_WRITE: u8 = 6;
const CMD_KEY_AT: u8 = 8;
const CMD_KEY_INFO: u8 = 9;
const KEY_COUNT: Key = Key::from_static("#KEY");
/// The length of an `io_struct_inband_t`.
const PROPERTY_MAX: usize = 4096;
/// The bit of the kernel's `System Capabilities` for graphics. A dark wake does without: it is the
/// `V` in the `[CDNVA]` of `pmset -g log`.
const GRAPHICS: u8 = 2;

/// A connection to AppleSMC. Closed on drop.
pub struct AppleSmc {
    conn: u32,
}

impl AppleSmc {
    pub fn open() -> Result<AppleSmc, SmcError> {
        let name = CString::new("AppleSMC").expect("a static name has no NUL");
        // SAFETY: plain IOKit calls with valid arguments; the lookup consumes the matching
        // dictionary, and the service object is released once opened.
        unsafe {
            let service = IOServiceGetMatchingService(0, IOServiceMatching(name.as_ptr()));
            if service == 0 {
                return Err(SmcError::NoService);
            }
            let mut conn = 0u32;
            let kr = IOServiceOpen(service, mach_task_self_, 0, &mut conn);
            IOObjectRelease(service);
            if kr != 0 {
                return Err(SmcError::Open(kr));
            }
            Ok(AppleSmc { conn })
        }
    }

    fn call(&self, input: &KeyData) -> Result<KeyData, SmcError> {
        let mut out = KeyData::default();
        let mut out_size = std::mem::size_of::<KeyData>();
        // SAFETY: input and output are 80-byte KeyData values that outlive the call, and the
        // sizes passed are theirs.
        let kr = unsafe {
            IOConnectCallStructMethod(
                self.conn,
                SELECTOR,
                (input as *const KeyData).cast(),
                std::mem::size_of::<KeyData>(),
                (&mut out as *mut KeyData).cast(),
                &mut out_size,
            )
        };
        if kr != 0 {
            return Err(SmcError::Kern(kr));
        }
        if out.result != 0 {
            return Err(SmcError::Result(out.result));
        }
        Ok(out)
    }
}

impl SmcIo for AppleSmc {
    fn key_count(&self) -> Result<u32, SmcError> {
        let (_, b) = self.read(KEY_COUNT)?;
        let b: [u8; 4] =
            b.as_slice().try_into().map_err(|_| SmcError::Size { key: KEY_COUNT, want: 4, got: b.len() })?;
        Ok(u32::from_be_bytes(b))
    }

    fn key_at(&self, index: u32) -> Result<Key, SmcError> {
        let input = KeyData { data8: CMD_KEY_AT, data32: index, ..Default::default() };
        Ok(Key::from_code(self.call(&input)?.key))
    }

    fn key_info(&self, key: Key) -> Result<KeyInfo, SmcError> {
        let input = KeyData { key: key.code(), data8: CMD_KEY_INFO, ..Default::default() };
        let info = self.call(&input)?.key_info;
        Ok(KeyInfo { size: info.data_size, ty: Key::from_code(info.data_type) })
    }

    fn read_with(&self, key: Key, info: KeyInfo) -> Result<Vec<u8>, SmcError> {
        let size = info.size as usize;
        if size == 0 || size > 32 {
            return Err(SmcError::TooLarge { key, size: info.size });
        }
        let mut input = KeyData { key: key.code(), data8: CMD_READ, ..Default::default() };
        input.key_info.data_size = info.size;
        Ok(self.call(&input)?.bytes[..size].to_vec())
    }

    fn write_with(&self, key: Key, info: KeyInfo, bytes: &[u8]) -> Result<(), SmcError> {
        if info.size as usize > 32 {
            return Err(SmcError::TooLarge { key, size: info.size });
        }
        if bytes.len() != info.size as usize {
            return Err(SmcError::Size { key, want: info.size, got: bytes.len() });
        }
        let mut input = KeyData { key: key.code(), data8: CMD_WRITE, ..Default::default() };
        input.key_info.data_size = info.size;
        input.bytes[..bytes.len()].copy_from_slice(bytes);
        self.call(&input).map(|_| ())
    }
}

impl Drop for AppleSmc {
    fn drop(&mut self) {
        // SAFETY: closing the connection this value opened, once.
        unsafe {
            IOServiceClose(self.conn);
        }
    }
}

/// Whether the Mac is awake only for its own upkeep, with the screen off, as it is now and then in
/// its sleep, for an hour at times. `None` when the kernel does not say.
pub fn dark_wake() -> Option<bool> {
    static ROOT: OnceLock<u32> = OnceLock::new();
    // SAFETY: a plain lookup by a name that ends with a NUL, which consumes the dictionary. The one
    // object is kept for as long as the process runs.
    let root =
        *ROOT.get_or_init(|| unsafe { IOServiceGetMatchingService(0, IOServiceMatching(c"IOPMrootDomain".as_ptr())) });
    let mut value = [0; PROPERTY_MAX];
    let mut size = PROPERTY_MAX as u32;
    // SAFETY: the name ends with a NUL, and the kernel writes no more than `size` bytes of `value`,
    // which outlives the call.
    let answer =
        unsafe { IORegistryEntryGetProperty(root, c"System Capabilities".as_ptr(), value.as_mut_ptr(), &mut size) };
    // A number of 64 bits, the lowest byte first.
    (root != 0 && answer == 0 && size == 8).then_some(value[0] & GRAPHICS == 0)
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_kernel_says_how_awake_the_mac_is() {
        // Which one depends on when this runs. A virtual Mac may not say.
        let shown =
            std::process::Command::new("/usr/sbin/ioreg").args(["-r", "-d1", "-c", "IOPMrootDomain"]).output().unwrap();
        let says = String::from_utf8_lossy(&shown.stdout).contains("\"System Capabilities\" = ");
        assert_eq!(super::dark_wake().is_some(), says);
    }
}
