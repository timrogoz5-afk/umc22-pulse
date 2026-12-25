//! Windows x64 ASIO ABI, also used by the standalone test hosts.
use windows::core::GUID;
pub type Ptr = *mut std::ffi::c_void;
pub const ID: GUID = GUID::from_u128(0x8dd397ee_6801_4ca3_95b7_9653ab71ef19);
pub const FACTORY: GUID = GUID::from_u128(0x00000001_0000_0000_c000_000000000046);
pub const UNKNOWN: GUID = GUID::from_u128(0x00000000_0000_0000_c000_000000000046);
pub type Message = unsafe extern "system" fn(i32, i32, Ptr, *mut f64) -> i32;

#[repr(C, packed(4))]
#[derive(Default, Copy, Clone)]
pub struct Callbacks {
    pub swap: Option<unsafe extern "system" fn(i32, i32)>,
    pub rate: Option<unsafe extern "system" fn(f64)>,
    pub msg: Option<Message>,
    pub time: Option<unsafe extern "system" fn(Ptr, i32, i32) -> Ptr>,
}
#[repr(C, packed(4))]
#[derive(Default, Copy, Clone)]
pub struct Buffer {
    pub input: i32,
    pub ch: i32,
    pub data: [Ptr; 2],
}
pub fn stereo() -> [Buffer; 4] {
    std::array::from_fn(|i| Buffer {
        input: i as i32 / 2,
        ch: i as i32 % 2,
        ..Default::default()
    })
}
#[repr(C)]
#[derive(Default)]
pub struct Channel {
    pub ch: i32,
    pub input: i32,
    pub active: i32,
    pub group: i32,
    pub kind: i32,
    pub name: [u8; 32],
}
#[repr(C)]
pub struct Clock {
    pub index: i32,
    pub channel: i32,
    pub group: i32,
    pub current: i32,
    pub name: [u8; 32],
}
#[repr(C)]
pub struct Stamp(pub u32, pub u32);
impl From<u64> for Stamp {
    fn from(x: u64) -> Self {
        Self((x >> 32) as u32, x as u32)
    }
}

macro_rules! table{
 ($name:ident,$($field:ident($($arg:ty),*) -> $ret:ty),* $(,)?)=>{
 #[repr(C)]
 pub struct $name{ $(pub $field:unsafe extern "system" fn(Ptr,$($arg),*)->$ret,)* }
 };
}
table!(Factory,
 query(*const GUID,*mut Ptr)->i32, add()->u32,release()->u32,
 create(Ptr,*const GUID,*mut Ptr)->i32, lock(i32)->i32);
table!(Asio,
 query(*const GUID,*mut Ptr)->i32,add()->u32,release()->u32,
 init(Ptr)->i32,name(*mut u8)->(),version()->i32,error(*mut u8)->(),
 start()->i32,stop()->i32,channels(*mut i32,*mut i32)->i32,latency(*mut i32,*mut i32)->i32,
 sizes(*mut i32,*mut i32,*mut i32,*mut i32)->i32,
 can_rate(f64)->i32,rate(*mut f64)->i32,set_rate(f64)->i32,
 clocks(*mut Clock,*mut i32)->i32,clock(i32)->i32,
 position(*mut Stamp,*mut Stamp)->i32,channel(*mut Channel)->i32,
 create(*mut Buffer,i32,i32,*const Callbacks)->i32,dispose()->i32,
 panel()->i32,future(i32,Ptr)->i32,output_ready()->i32);
const _: () = {
    assert!(size_of::<Ptr>() == 8);
    assert!(size_of::<Channel>() == 52);
    assert!(size_of::<Buffer>() == 24);
    assert!(size_of::<Callbacks>() == 32);
    assert!(size_of::<Asio>() == 24 * 8);
};

pub const SUCCESS: i32 = 0x3f4847a0;
pub const DIAGNOSTICS: i32 = 0x554d4304;
pub const STAGES: [&str; 12] = [
    "", "session", "COM open", "init", "rate", "packet", "format", "buffers", "latency", "start",
    "warmup", "event",
];
pub fn diagnostic([stage, code, value]: [u32; 3]) -> String {
    if stage == 0 {
        return String::new();
    }
    let label = STAGES.get(stage as usize).unwrap_or(&"unknown");
    format!("ASIO {label} 0x{code:08X}, value {}", value as i32)
}

/// Test host only. Require a specific backend without persistent changes.
pub const TEST_BACKEND: i32 = 0x554d4305;
