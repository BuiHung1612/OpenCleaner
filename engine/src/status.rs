//! Dashboard readings, taken in-process (no collector to start). CPU figures, for the
//! machine and per process, are the change since the previous reading; the very first
//! reading samples twice, 250 ms apart.

use serde::Serialize;
use std::sync::Mutex;
use std::time::{Duration, Instant};

// Process Doctor needs this one system value without collecting disks or changing
// the Dashboard's sampling baseline.
#[cfg(target_os = "macos")]
pub(crate) use platform::memory_pressure;
#[cfg(not(target_os = "macos"))]
pub(crate) fn memory_pressure() -> Option<String> { None }

#[derive(Clone, Debug, Default, Serialize)]
pub struct Status {
    pub hardware: Hardware,
    /// e.g. "3d 4h"
    pub uptime: String,
    /// The same in seconds, for the app to word in the user's language
    pub uptime_secs: Option<u64>,
    pub cpu: Cpu,
    pub memory: Memory,
    pub disks: Vec<Disk>,
    /// Bytes in the Trash / Recycle Bin, when readable.
    pub trash_size: Option<u64>,
    pub top_processes: Vec<Process>,
    /// The same list ordered by memory, for the Memory detail
    pub top_memory: Vec<Process>,
    /// GPU utilization percent (macOS), when readable
    pub gpu: Option<f64>,
    pub network: Option<Network>,
    /// None on desktops
    pub battery: Option<Battery>,
    /// Top 8 apps by memory, processes grouped by app bundle
    pub top_apps: Vec<App>,
    /// The busiest apps by CPU (`top_apps` is ordered by memory)
    pub top_apps_cpu: Vec<App>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Core {
    /// percent 0-100
    pub usage: f64,
    /// "performance" | "efficiency" | null
    pub kind: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Network {
    pub down_bps: f64,
    pub up_bps: f64,
    /// bytes since boot, over the interfaces that are up (loopback excluded)
    pub total_down: u64,
    pub total_up: u64,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Battery {
    pub percent: f64,
    pub charging: bool,
    pub cycles: Option<u32>,
    /// maximum capacity as a percent of the design capacity
    pub health_percent: Option<f64>,
    /// magnitude of the current charge or discharge power
    pub power_w: Option<f64>,
    pub minutes_remaining: Option<u32>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct App {
    pub name: String,
    pub processes: u32,
    /// percent of one core, summed over its processes
    pub cpu: f64,
    pub memory_bytes: u64,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Hardware {
    pub model: String,
    pub cpu_model: String,
    pub total_ram: String,
    pub os_version: String,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Cpu {
    /// percent of all cores
    pub usage: f64,
    pub cores: usize,
    pub load1: Option<f64>,
    pub load5: Option<f64>,
    pub load15: Option<f64>,
    /// percent of all cores spent in user code / in the kernel (macOS only)
    pub user: Option<f64>,
    pub system: Option<f64>,
    pub per_core: Vec<Core>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Memory {
    pub total: u64,
    pub used: u64,
    pub used_percent: f64,
    /// Not in use at all (file caches count as used here, unlike in `used`)
    pub free: u64,
    /// Breakdown as Activity Monitor shows it (macOS only)
    pub app: Option<u64>,
    pub wired: Option<u64>,
    pub compressed: Option<u64>,
    pub cached: Option<u64>,
    pub swap_used: Option<u64>,
    pub swap_total: Option<u64>,
    /// "normal" | "warning" | "critical"
    pub pressure: Option<String>,
    /// per second, since the previous reading (macOS only)
    pub swapins_per_s: Option<f64>,
    pub swapouts_per_s: Option<f64>,
    pub pageins_per_s: Option<f64>,
    pub pageouts_per_s: Option<f64>,
    /// uncompressed bytes / bytes the compressor occupies
    pub compression_ratio: Option<f64>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Disk {
    pub mount: String,
    pub total: u64,
    pub used: u64,
    pub used_percent: f64,
    /// Space macOS frees on demand (macOS only)
    pub purgeable: Option<u64>,
    /// Local Time Machine snapshots (macOS only)
    pub snapshots: Option<u32>,
    pub read_bps: Option<f64>,
    pub write_bps: Option<f64>,
    /// e.g. "Verified"; None when the drive does not report it
    pub smart: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Process {
    pub pid: i32,
    pub name: String,
    /// percent of one core, like Activity Monitor
    pub cpu: f64,
    pub memory_bytes: u64,
}

/// What a reading compares against.
#[derive(Clone)]
struct Sample {
    at: Instant,
    cpu: platform::CpuTicks,
    procs: Vec<(i32, u64)>, // pid, cpu time in ns
    counters: Counters,
}

/// Cumulative counters the dashboard turns into rates; each is None when unreadable.
#[derive(Clone, Default)]
pub struct Counters {
    /// per logical CPU: user, system, idle, nice ticks (32-bit, they wrap)
    cores: Vec<[u32; 4]>,
    /// pageins, pageouts, swapins, swapouts
    vm: Option<[u64; 4]>,
    /// bytes read, written (all block storage drivers)
    disk: Option<[u64; 2]>,
    /// bytes in, out (interfaces that are up, no loopback)
    net: Option<[u64; 2]>,
}

static LAST: Mutex<Option<Sample>> = Mutex::new(None);

pub fn trash_size() -> Option<u64> {
    platform::trash_size()
}

pub fn read(include_trash: bool) -> Status {
    let mut last = LAST.lock().unwrap();
    let first = last.is_none();
    if first {
        *last = Some(sample());
        std::thread::sleep(Duration::from_millis(250));
    }
    let prev = last.take().unwrap();
    let now = sample();
    // Release the lock before anything slow (tmutil, diskutil): other readers must not wait.
    *last = Some(now.clone());
    drop(last);
    let elapsed_ns = now.at.duration_since(prev.at).as_nanos().max(1) as f64;

    let cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    let load = platform::loads();
    let split = platform::cpu_split(&prev.cpu, &now.cpu);
    let cpu = Cpu {
        usage: platform::cpu_usage(&prev.cpu, &now.cpu),
        cores,
        load1: load.map(|l| l[0]),
        load5: load.map(|l| l[1]),
        load15: load.map(|l| l[2]),
        user: split.map(|s| s.0),
        system: split.map(|s| s.1),
        per_core: prev
            .counters
            .cores
            .iter()
            .zip(&now.counters.cores)
            .zip(platform::core_kinds(now.counters.cores.len()))
            .map(|((a, b), kind)| Core {
                usage: core_usage(a, b),
                kind,
            })
            .collect(),
    };

    let mut procs: Vec<Process> = platform::processes()
        .into_iter()
        .map(|(pid, name, cpu_ns, memory_bytes)| {
            let before = prev.procs.iter().find(|p| p.0 == pid).map(|p| p.1);
            let cpu = before
                .map(|b| cpu_ns.saturating_sub(b) as f64 / elapsed_ns * 100.0)
                .unwrap_or(0.0);
            Process {
                pid,
                name,
                cpu,
                memory_bytes,
            }
        })
        .collect();
    // The first reading spans only those 250 ms, which in the app is its own launch: it would
    // show OpenCleaner busy (~25 %) until the next reading. Later readings span the time
    // since the previous one and list the app like any other process.
    if first {
        procs.retain(|p| p.pid != std::process::id() as i32);
    }
    procs.sort_by(|a, b| {
        b.cpu
            .total_cmp(&a.cpu)
            .then(b.memory_bytes.cmp(&a.memory_bytes))
    });
    let mut top_apps = group_apps(
        procs.iter().map(|p| {
            let app = platform::app_of(p.pid);
            (app.unwrap_or_else(|| p.name.clone()), p.cpu, p.memory_bytes)
        }),
        usize::MAX,
    );
    let mut top_apps_cpu = top_apps.clone();
    top_apps_cpu.sort_by(|a, b| b.cpu.total_cmp(&a.cpu).then_with(|| a.name.cmp(&b.name)));
    top_apps_cpu.truncate(8);
    top_apps.truncate(8);
    let mut by_mem = procs.clone();
    by_mem.sort_by_key(|p| std::cmp::Reverse(p.memory_bytes));
    by_mem.truncate(10);
    procs.truncate(10);

    let secs = elapsed_ns / 1e9;
    let (pc, nc) = (&prev.counters, &now.counters);
    let mut memory = platform::memory();
    memory.pageins_per_s = rate_at(&pc.vm, &nc.vm, 0, secs);
    memory.pageouts_per_s = rate_at(&pc.vm, &nc.vm, 1, secs);
    memory.swapins_per_s = rate_at(&pc.vm, &nc.vm, 2, secs);
    memory.swapouts_per_s = rate_at(&pc.vm, &nc.vm, 3, secs);
    let mut disks = platform::disks();
    if let Some(d) = disks.first_mut() {
        d.read_bps = rate_at(&pc.disk, &nc.disk, 0, secs);
        d.write_bps = rate_at(&pc.disk, &nc.disk, 1, secs);
    }
    let network = nc.net.map(|n| Network {
        down_bps: rate_at(&pc.net, &nc.net, 0, secs).unwrap_or(0.0),
        up_bps: rate_at(&pc.net, &nc.net, 1, secs).unwrap_or(0.0),
        total_down: n[0],
        total_up: n[1],
    });

    Status {
        gpu: platform::gpu(),
        battery: platform::battery(),
        network,
        top_apps,
        top_apps_cpu,
        hardware: platform::hardware(),
        uptime: platform::uptime().map(format_uptime).unwrap_or_default(),
        uptime_secs: platform::uptime().map(|d| d.as_secs()),
        trash_size: if include_trash { trash_size() } else { None },
        top_processes: procs,
        top_memory: by_mem,
        cpu,
        memory,
        disks,
    }
}

fn sample() -> Sample {
    Sample {
        at: Instant::now(),
        cpu: platform::cpu_ticks(),
        procs: platform::processes()
            .into_iter()
            .map(|(pid, _, ns, _)| (pid, ns))
            .collect(),
        counters: platform::counters(),
    }
}

/// Per second between two readings of a cumulative counter; None when it went backwards
/// (a drive was removed, the counter was reset) or is unreadable.
fn rate_at<const N: usize>(
    prev: &Option<[u64; N]>,
    now: &Option<[u64; N]>,
    i: usize,
    secs: f64,
) -> Option<f64> {
    let (a, b) = (prev.as_ref()?[i], now.as_ref()?[i]);
    (b >= a && secs > 0.0).then(|| (b - a) as f64 / secs)
}

/// Busy percent of one core between two readings of its [user, system, idle, nice] ticks.
fn core_usage(a: &[u32; 4], b: &[u32; 4]) -> f64 {
    let d: Vec<u64> = (0..4).map(|i| b[i].wrapping_sub(a[i]) as u64).collect();
    let total: u64 = d.iter().sum();
    if total == 0 {
        return 0.0;
    }
    (d[0] + d[1] + d[3]) as f64 / total as f64 * 100.0
}

/// Uncompressed bytes per byte the compressor occupies; None for an idle compressor.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn compression_ratio(uncompressed_pages: u64, compressed_pages: u64) -> Option<f64> {
    (uncompressed_pages > 0 && compressed_pages > 0)
        .then(|| uncompressed_pages as f64 / compressed_pages as f64)
}

/// "Google Chrome" for /Applications/Google Chrome.app/Contents/Frameworks/.../Helper: the
/// outermost .app folder of an executable path.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn app_bundle_name(path: &str) -> Option<String> {
    path.split('/')
        .find_map(|c| c.strip_suffix(".app").filter(|n| !n.is_empty()))
        .map(str::to_owned)
}

/// Sum (name, cpu, memory) rows by name; the `limit` largest by memory.
fn group_apps(rows: impl IntoIterator<Item = (String, f64, u64)>, limit: usize) -> Vec<App> {
    let mut by_name: std::collections::HashMap<String, App> = Default::default();
    for (name, cpu, memory_bytes) in rows {
        let app = by_name.entry(name.clone()).or_insert_with(|| App {
            name,
            ..Default::default()
        });
        app.processes += 1;
        app.cpu += cpu;
        app.memory_bytes += memory_bytes;
    }
    let mut apps: Vec<App> = by_name.into_values().collect();
    apps.sort_by(|a, b| {
        b.memory_bytes
            .cmp(&a.memory_bytes)
            .then_with(|| a.name.cmp(&b.name))
    });
    apps.truncate(limit);
    apps
}

/// Sum of the bytes in / out of the interfaces that are up and not loopback in a
/// NET_RT_IFLIST2 dump (if_msghdr2 records: msglen u16 @0, type u8 @3, flags i32 @8,
/// if_data64 @32 with ibytes @96 and obytes @104).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn parse_iflist2(buf: &[u8]) -> Option<[u64; 2]> {
    const RTM_IFINFO2: u8 = 0x12;
    const IFF_UP: i32 = 0x1;
    const IFF_LOOPBACK: i32 = 0x8;
    let u64_at = |b: &[u8], o: usize| u64::from_ne_bytes(b[o..o + 8].try_into().unwrap());
    let (mut off, mut total, mut any) = (0usize, [0u64; 2], false);
    while off + 4 <= buf.len() {
        let len = u16::from_ne_bytes([buf[off], buf[off + 1]]) as usize;
        if len < 4 || off + len > buf.len() {
            break;
        }
        let m = &buf[off..off + len];
        if m[3] == RTM_IFINFO2 && len >= 112 {
            let flags = i32::from_ne_bytes(m[8..12].try_into().unwrap());
            if flags & IFF_UP != 0 && flags & IFF_LOOPBACK == 0 {
                total[0] += u64_at(m, 96);
                total[1] += u64_at(m, 104);
                any = true;
            }
        }
        off += len;
    }
    any.then_some(total)
}

/// Battery current as signed mA: some firmwares store it as an unsigned 32-bit number.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn signed_ma(v: i64) -> i64 {
    if v > i32::MAX as i64 && v <= u32::MAX as i64 {
        v as u32 as i32 as i64
    } else {
        v
    }
}

/// Snapshots in `tmutil listlocalsnapshots` output.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn count_snapshots(out: &str) -> u32 {
    out.lines()
        .filter(|l| l.starts_with("com.apple.TimeMachine"))
        .count() as u32
}

fn format_uptime(d: Duration) -> String {
    let mins = d.as_secs() / 60;
    let (days, hours, minutes) = (mins / 1440, mins / 60 % 24, mins % 60);
    if days > 0 {
        format!("{days}d {hours}h")
    } else if hours > 0 {
        format!("{hours}h {minutes}m")
    } else {
        format!("{minutes}m")
    }
}

/// Only digits and dots ("2.1.328"): a version, not a name (some tools install each
/// version as an executable named after it).
fn version_like(name: &str) -> bool {
    name.contains(|c: char| c.is_ascii_digit())
        && name.chars().all(|c| c.is_ascii_digit() || c == '.')
}

/// A process name people recognise: for a version-like name, the nearest folder of its
/// executable that is a name ("claude" for ~/.local/share/claude/versions/2.1.328).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn process_name(
    name: String,
    exe: impl FnOnce() -> Option<std::path::PathBuf>,
) -> String {
    if !version_like(&name) {
        return name;
    }
    let Some(exe) = exe() else { return name };
    exe.iter()
        .rev()
        .filter_map(|c| c.to_str())
        .find(|c| !version_like(c) && !matches!(*c, "versions" | "bin" | "MacOS" | "Current"))
        .map_or(name, str::to_owned)
}

fn format_gb(bytes: u64) -> String {
    format!("{} GB", (bytes as f64 / (1u64 << 30) as f64).round())
}

// libc marks its Mach bindings deprecated in favour of the mach2 crate; they are the same
// calls, and one fewer dependency.
#[cfg(target_os = "macos")]
#[allow(deprecated)]
mod platform {
    use super::{
        Battery, Counters, Disk, Hardware, Memory, app_bundle_name, compression_ratio, format_gb,
    };
    use std::ffi::{CStr, CString, c_int};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    pub type CpuTicks = [u64; 4]; // user, system, idle, nice

    unsafe extern "C" {
        fn getloadavg(loadavg: *mut f64, nelem: c_int) -> c_int;
    }

    /// The name people know the Mac by ("Mac mini (2023)"); Apple silicon Macs keep it in
    /// the device tree. Intel Macs do not: the caller falls back to hw.model.
    fn product_name() -> Option<String> {
        use std::ffi::{c_char, c_void};
        #[link(name = "IOKit", kind = "framework")]
        unsafe extern "C" {
            fn IORegistryEntryFromPath(main_port: u32, path: *const c_char) -> u32;
            fn IORegistryEntryCreateCFProperty(
                entry: u32,
                key: *const c_void,
                allocator: *const c_void,
                options: u32,
            ) -> *const c_void;
            fn IOObjectRelease(object: u32) -> i32;
        }
        #[link(name = "CoreFoundation", kind = "framework")]
        unsafe extern "C" {
            fn CFStringCreateWithCString(
                alloc: *const c_void,
                s: *const c_char,
                encoding: u32,
            ) -> *const c_void;
            fn CFGetTypeID(cf: *const c_void) -> usize;
            fn CFDataGetTypeID() -> usize;
            fn CFDataGetLength(data: *const c_void) -> isize;
            fn CFDataGetBytePtr(data: *const c_void) -> *const u8;
            fn CFRelease(cf: *const c_void);
        }
        unsafe {
            let entry = IORegistryEntryFromPath(0, c"IODeviceTree:/product".as_ptr());
            if entry == 0 {
                return None;
            }
            let key =
                CFStringCreateWithCString(std::ptr::null(), c"product-name".as_ptr(), 0x0800_0100);
            let data = IORegistryEntryCreateCFProperty(entry, key, std::ptr::null(), 0);
            CFRelease(key);
            IOObjectRelease(entry);
            if data.is_null() {
                return None;
            }
            let name = (CFGetTypeID(data) == CFDataGetTypeID()).then(|| {
                let bytes = std::slice::from_raw_parts(
                    CFDataGetBytePtr(data),
                    CFDataGetLength(data).max(0) as usize,
                );
                String::from_utf8_lossy(bytes)
                    .trim_end_matches('\0')
                    .to_string()
            });
            CFRelease(data);
            name.filter(|n| !n.is_empty())
        }
    }

    fn sysctl_string(name: &str) -> String {
        let c = CString::new(name).unwrap();
        let mut len = 0usize;
        unsafe {
            if libc::sysctlbyname(
                c.as_ptr(),
                std::ptr::null_mut(),
                &mut len,
                std::ptr::null_mut(),
                0,
            ) != 0
                || len == 0
            {
                return String::new();
            }
            let mut buf = vec![0u8; len];
            if libc::sysctlbyname(
                c.as_ptr(),
                buf.as_mut_ptr().cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            ) != 0
            {
                return String::new();
            }
            CStr::from_bytes_until_nul(&buf)
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default()
        }
    }

    fn sysctl_value<T: Copy + Default>(name: &str) -> Option<T> {
        let c = CString::new(name).unwrap();
        let mut v = T::default();
        let mut len = std::mem::size_of::<T>();
        let rc = unsafe {
            libc::sysctlbyname(
                c.as_ptr(),
                (&mut v as *mut T).cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        (rc == 0).then_some(v)
    }

    pub fn cpu_ticks() -> CpuTicks {
        let mut info: libc::host_cpu_load_info = unsafe { std::mem::zeroed() };
        let mut count = libc::HOST_CPU_LOAD_INFO_COUNT;
        let rc = unsafe {
            libc::host_statistics(
                libc::mach_host_self(),
                libc::HOST_CPU_LOAD_INFO,
                (&mut info as *mut libc::host_cpu_load_info).cast(),
                &mut count,
            )
        };
        if rc != 0 {
            return [0; 4];
        }
        let t = info.cpu_ticks;
        [
            t[libc::CPU_STATE_USER as usize] as u64,
            t[libc::CPU_STATE_SYSTEM as usize] as u64,
            t[libc::CPU_STATE_IDLE as usize] as u64,
            t[libc::CPU_STATE_NICE as usize] as u64,
        ]
    }

    pub fn cpu_usage(a: &CpuTicks, b: &CpuTicks) -> f64 {
        let d: Vec<u64> = (0..4).map(|i| b[i].wrapping_sub(a[i])).collect();
        let total = d.iter().sum::<u64>();
        if total == 0 {
            return 0.0;
        }
        (d[0] + d[1] + d[3]) as f64 / total as f64 * 100.0
    }

    pub fn loads() -> Option<[f64; 3]> {
        let mut l = [0f64; 3];
        (unsafe { getloadavg(l.as_mut_ptr(), 3) } == 3).then_some(l)
    }

    /// (user + nice, system) percent of all cores between two readings
    pub fn cpu_split(a: &CpuTicks, b: &CpuTicks) -> Option<(f64, f64)> {
        let d: Vec<u64> = (0..4).map(|i| b[i].wrapping_sub(a[i])).collect();
        let total = d.iter().sum::<u64>();
        (total > 0).then(|| {
            (
                (d[0] + d[3]) as f64 / total as f64 * 100.0,
                d[1] as f64 / total as f64 * 100.0,
            )
        })
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct SwapUsage {
        total: u64,
        avail: u64,
        used: u64,
        pagesize: u32,
        encrypted: bool,
    }

    pub(crate) fn memory_pressure() -> Option<String> {
        sysctl_value::<i32>("kern.memorystatus_vm_pressure_level").map(|l| {
            match l {
                4.. => "critical",
                2.. => "warning",
                _ => "normal",
            }
            .to_string()
        })
    }

    pub fn memory() -> Memory {
        let total: u64 = sysctl_value("hw.memsize").unwrap_or(0);
        let mut vm: libc::vm_statistics64 = unsafe { std::mem::zeroed() };
        let mut count = libc::HOST_VM_INFO64_COUNT;
        let rc = unsafe {
            libc::host_statistics64(
                libc::mach_host_self(),
                libc::HOST_VM_INFO64,
                (&mut vm as *mut libc::vm_statistics64).cast(),
                &mut count,
            )
        };
        let page: u64 = sysctl_value::<u64>("hw.pagesize").unwrap_or(16384);
        // Activity Monitor's "Memory Used": app memory + wired + compressed
        let used = if rc == 0 {
            let app = (vm.internal_page_count as u64).saturating_sub(vm.purgeable_count as u64);
            (app + vm.wire_count as u64 + vm.compressor_page_count as u64) * page
        } else {
            0
        };
        let free = if rc == 0 {
            vm.free_count as u64 * page
        } else {
            0
        };
        let vm_ok = |v: u64| (rc == 0).then_some(v * page);
        let swap = sysctl_value::<SwapUsage>("vm.swapusage");
        Memory {
            total,
            used,
            used_percent: if total > 0 {
                used as f64 / total as f64 * 100.0
            } else {
                0.0
            },
            free,
            app: vm_ok((vm.internal_page_count as u64).saturating_sub(vm.purgeable_count as u64)),
            wired: vm_ok(vm.wire_count as u64),
            compressed: vm_ok(vm.compressor_page_count as u64),
            cached: vm_ok(vm.external_page_count as u64 + vm.purgeable_count as u64),
            swap_used: swap.map(|s| s.used),
            swap_total: swap.map(|s| s.total),
            pressure: memory_pressure(),
            compression_ratio: (rc == 0)
                .then(|| {
                    compression_ratio(
                        vm.total_uncompressed_pages_in_compressor,
                        vm.compressor_page_count as u64,
                    )
                })
                .flatten(),
            ..Default::default()
        }
    }

    pub fn disks() -> Vec<Disk> {
        // the Data volume holds what users fill; it shares its container with "/"
        let path = if std::path::Path::new("/System/Volumes/Data").exists() {
            "/System/Volumes/Data"
        } else {
            "/"
        };
        let c = CString::new(path).unwrap();
        let mut st: libc::statfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statfs(c.as_ptr(), &mut st) } != 0 {
            return Vec::new();
        }
        let total = st.f_blocks * st.f_bsize as u64;
        let avail = st.f_bavail * st.f_bsize as u64;
        let used = total.saturating_sub(avail);
        vec![Disk {
            mount: "/".into(),
            total,
            used,
            used_percent: if total > 0 {
                used as f64 / total as f64 * 100.0
            } else {
                0.0
            },
            purgeable: important_capacity(path).map(|i| i.saturating_sub(avail)),
            snapshots: snapshots(),
            smart: smart(),
            ..Default::default()
        }]
    }

    pub fn hardware() -> Hardware {
        let total: u64 = sysctl_value("hw.memsize").unwrap_or(0);
        Hardware {
            model: product_name().unwrap_or_else(|| sysctl_string("hw.model")),
            cpu_model: sysctl_string("machdep.cpu.brand_string"),
            total_ram: format_gb(total),
            os_version: format!("macOS {}", sysctl_string("kern.osproductversion")),
        }
    }

    pub fn uptime() -> Option<Duration> {
        let boot: libc::timeval = sysctl_value("kern.boottime")?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?;
        now.checked_sub(Duration::from_secs(boot.tv_sec as u64))
    }

    /// What emptying the Trash frees, as System Junk counts it: blocks a clone shares with
    /// a file outside (an app copy that Slim Apps kept, say) stay in use after emptying.
    /// Measured again only when the Trash folder itself changed (something put in or taken
    /// out changes its modification time): the Dashboard may read every few seconds.
    pub fn trash_size() -> Option<u64> {
        use std::sync::Mutex;
        static LAST: Mutex<Option<(std::time::SystemTime, Option<u64>)>> = Mutex::new(None);
        let ctx = crate::context::Context::from_env().ok()?;
        let trash = ctx.home.join(".Trash");
        let policy = crate::guard::ScanExclusions::load(&ctx).ok()?;
        if policy.overlaps_tree(&trash) { return None; }
        let changed = std::fs::metadata(&trash).and_then(|m| m.modified()).ok();
        if let (Some(t), Ok(last)) = (changed, LAST.lock())
            && let Some((when, size)) = *last
            && when == t
        {
            return size;
        }
        let size = measure_trash(&trash);
        if let (Some(t), Ok(mut last)) = (changed, LAST.lock()) {
            *last = Some((t, size));
        }
        size
    }

    fn measure_trash(trash: &std::path::Path) -> Option<u64> {
        let opts = crate::size::Options {
            mode: crate::size::Mode::Freed,
            ..Default::default()
        };
        let r = crate::size::measure(trash, &opts).ok()?;
        (!r.permission_only || r.bytes > 0).then_some(r.bytes)
    }

    /// Only asked for version-like names (see `process_name`).
    fn pid_path(pid: i32) -> Option<std::path::PathBuf> {
        use std::os::unix::ffi::OsStringExt;
        let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        let n = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
        buf.truncate(n.max(0) as usize);
        (n > 0).then(|| std::ffi::OsString::from_vec(buf).into())
    }

    // ---- Core Foundation / IOKit helpers: every object taken is released on drop ----

    mod cf {
        use std::ffi::{CStr, c_void};
        pub type Ref = *const c_void;

        #[link(name = "CoreFoundation", kind = "framework")]
        unsafe extern "C" {
            fn CFStringCreateWithCString(alloc: Ref, s: *const i8, encoding: u32) -> Ref;
            fn CFDictionaryGetValue(dict: Ref, key: Ref) -> Ref;
            fn CFDictionaryGetTypeID() -> usize;
            fn CFGetTypeID(cf: Ref) -> usize;
            fn CFNumberGetTypeID() -> usize;
            fn CFNumberGetValue(number: Ref, kind: isize, out: *mut c_void) -> u8;
            fn CFBooleanGetTypeID() -> usize;
            fn CFBooleanGetValue(b: Ref) -> u8;
            fn CFDataGetTypeID() -> usize;
            fn CFDataGetLength(data: Ref) -> isize;
            fn CFDataGetBytePtr(data: Ref) -> *const u8;
            fn CFRelease(cf: Ref);
        }

        /// A +1 reference, released on drop.
        pub struct Owned(pub Ref);
        impl Owned {
            pub fn new(r: Ref) -> Option<Self> {
                // `then`, not `then_some`: that builds `Self(r)` first and would CFRelease(NULL) on drop
                (!r.is_null()).then(|| Self(r))
            }
        }
        impl Drop for Owned {
            fn drop(&mut self) {
                unsafe { CFRelease(self.0) }
            }
        }

        /// The (borrowed) value under `key` of a dictionary; null for anything else.
        pub fn dict_get(dict: Ref, key: &CStr) -> Ref {
            if dict.is_null() || unsafe { CFGetTypeID(dict) != CFDictionaryGetTypeID() } {
                return std::ptr::null();
            }
            let Some(k) = Owned::new(unsafe {
                CFStringCreateWithCString(std::ptr::null(), key.as_ptr(), 0x0800_0100)
            }) else {
                return std::ptr::null();
            };
            unsafe { CFDictionaryGetValue(dict, k.0) }
        }

        pub fn i64_of(v: Ref) -> Option<i64> {
            if v.is_null() || unsafe { CFGetTypeID(v) != CFNumberGetTypeID() } {
                return None;
            }
            let mut out = 0i64;
            // kCFNumberSInt64Type
            (unsafe { CFNumberGetValue(v, 4, (&mut out as *mut i64).cast()) } != 0).then_some(out)
        }

        pub fn bool_of(v: Ref) -> Option<bool> {
            (!v.is_null() && unsafe { CFGetTypeID(v) == CFBooleanGetTypeID() })
                .then(|| unsafe { CFBooleanGetValue(v) } != 0)
        }

        pub fn data_of(v: Ref) -> Option<Vec<u8>> {
            if v.is_null() || unsafe { CFGetTypeID(v) != CFDataGetTypeID() } {
                return None;
            }
            let bytes = unsafe {
                std::slice::from_raw_parts(CFDataGetBytePtr(v), CFDataGetLength(v).max(0) as usize)
            };
            Some(bytes.to_vec())
        }

        #[cfg(test)]
        mod tests {
            use super::*;

            #[test]
            fn a_null_reference_is_none_and_never_released() {
                // used to CFRelease(NULL) and trap on machines lacking a registry property
                assert!(Owned::new(std::ptr::null()).is_none());
            }
        }
    }

    mod io {
        use super::cf::{self, Ref};
        use std::ffi::{CStr, c_char};

        #[link(name = "IOKit", kind = "framework")]
        unsafe extern "C" {
            fn IOServiceMatching(name: *const c_char) -> Ref;
            fn IOServiceGetMatchingServices(main_port: u32, matching: Ref, it: *mut u32) -> i32;
            fn IOIteratorNext(it: u32) -> u32;
            fn IORegistryEntryFromPath(main_port: u32, path: *const c_char) -> u32;
            fn IORegistryEntryCreateCFProperty(
                entry: u32,
                key: Ref,
                alloc: Ref,
                options: u32,
            ) -> Ref;
            fn IOObjectRelease(object: u32) -> i32;
        }
        #[link(name = "CoreFoundation", kind = "framework")]
        unsafe extern "C" {
            fn CFStringCreateWithCString(alloc: Ref, s: *const c_char, encoding: u32) -> Ref;
        }

        /// A registry entry, released on drop.
        pub struct Obj(u32);
        impl Drop for Obj {
            fn drop(&mut self) {
                unsafe { IOObjectRelease(self.0) };
            }
        }
        impl Obj {
            pub fn prop(&self, key: &CStr) -> Option<cf::Owned> {
                let k = cf::Owned::new(unsafe {
                    CFStringCreateWithCString(std::ptr::null(), key.as_ptr(), 0x0800_0100)
                })?;
                cf::Owned::new(unsafe {
                    IORegistryEntryCreateCFProperty(self.0, k.0, std::ptr::null(), 0)
                })
            }
            /// A number property
            pub fn int(&self, key: &CStr) -> Option<i64> {
                self.prop(key).and_then(|p| cf::i64_of(p.0))
            }
            pub fn flag(&self, key: &CStr) -> Option<bool> {
                self.prop(key).and_then(|p| cf::bool_of(p.0))
            }
        }

        /// Every service of an IOKit class.
        pub fn services(class: &CStr) -> Vec<Obj> {
            let mut out = Vec::new();
            let mut it = 0u32;
            // the matching dictionary is consumed by the call
            let rc = unsafe {
                IOServiceGetMatchingServices(0, IOServiceMatching(class.as_ptr()), &mut it)
            };
            if rc != 0 {
                return out;
            }
            loop {
                let o = unsafe { IOIteratorNext(it) };
                if o == 0 {
                    break;
                }
                out.push(Obj(o));
            }
            unsafe { IOObjectRelease(it) };
            out
        }

        pub fn from_path(path: &CStr) -> Option<Obj> {
            let o = unsafe { IORegistryEntryFromPath(0, path.as_ptr()) };
            (o != 0).then(|| Obj(o))
        }
    }

    /// Result of `f`, rerun only when older than `ttl`.
    fn cached<T: Clone>(
        slot: &Mutex<Option<(Instant, T)>>,
        ttl: Duration,
        f: impl FnOnce() -> T,
    ) -> T {
        if let Ok(g) = slot.lock()
            && let Some((at, v)) = &*g
            && at.elapsed() < ttl
        {
            return v.clone();
        }
        let v = f();
        if let Ok(mut g) = slot.lock() {
            *g = Some((Instant::now(), v.clone()));
        }
        v
    }

    fn command_output(cmd: &str, args: &[&str]) -> Option<Vec<u8>> {
        let out = std::process::Command::new(cmd).args(args).output().ok()?;
        out.status.success().then_some(out.stdout)
    }

    // ---- readings ----

    /// GPU busy percent: the busiest accelerator.
    pub fn gpu() -> Option<f64> {
        io::services(c"IOAccelerator")
            .iter()
            .filter_map(|s| {
                let stats = s.prop(c"PerformanceStatistics")?;
                cf::i64_of(cf::dict_get(stats.0, c"Device Utilization %"))
            })
            .max()
            .map(|v| v as f64)
    }

    /// user, system, idle, nice ticks of every logical CPU.
    #[allow(clippy::chunks_exact_to_as_chunks)] // as_chunks needs a newer toolchain
    fn core_ticks() -> Vec<[u32; 4]> {
        let mut n: libc::natural_t = 0;
        let mut info: libc::processor_info_array_t = std::ptr::null_mut();
        let mut count: libc::mach_msg_type_number_t = 0;
        let rc = unsafe {
            libc::host_processor_info(
                libc::mach_host_self(),
                libc::PROCESSOR_CPU_LOAD_INFO,
                &mut n,
                &mut info,
                &mut count,
            )
        };
        if rc != 0 || info.is_null() {
            return Vec::new();
        }
        let ticks = unsafe { std::slice::from_raw_parts(info as *const u32, count as usize) }
            .chunks_exact(4) // CPU_STATE_MAX
            .map(|c| {
                [
                    c[libc::CPU_STATE_USER as usize],
                    c[libc::CPU_STATE_SYSTEM as usize],
                    c[libc::CPU_STATE_IDLE as usize],
                    c[libc::CPU_STATE_NICE as usize],
                ]
            })
            .collect();
        // the array is ours to give back
        unsafe {
            libc::vm_deallocate(
                libc::mach_task_self(),
                info as libc::vm_address_t,
                count as usize * 4,
            )
        };
        ticks
    }

    /// "performance" / "efficiency" per logical CPU, from the device tree's cluster-type
    /// (E cores enumerate first on Apple silicon: cpu0 is "E"); None on Intel.
    pub fn core_kinds(n: usize) -> Vec<Option<String>> {
        // a failed first reading (n == 0) must not pin an empty list for the whole session
        if n == 0 {
            return Vec::new();
        }
        static KINDS: std::sync::OnceLock<Vec<Option<String>>> = std::sync::OnceLock::new();
        let kinds = KINDS.get_or_init(|| {
            (0..n)
                .map(|i| {
                    let path = CString::new(format!("IODeviceTree:/cpus/cpu{i}")).ok()?;
                    let data = io::from_path(&path)?.prop(c"cluster-type")?;
                    match cf::data_of(data.0)?.first()? {
                        b'P' => Some("performance".to_string()),
                        b'E' => Some("efficiency".to_string()),
                        _ => None,
                    }
                })
                .collect()
        });
        (0..n).map(|i| kinds.get(i).cloned().flatten()).collect()
    }

    fn vm_stats() -> Option<libc::vm_statistics64> {
        let mut vm: libc::vm_statistics64 = unsafe { std::mem::zeroed() };
        let mut count = libc::HOST_VM_INFO64_COUNT;
        let rc = unsafe {
            libc::host_statistics64(
                libc::mach_host_self(),
                libc::HOST_VM_INFO64,
                (&mut vm as *mut libc::vm_statistics64).cast(),
                &mut count,
            )
        };
        (rc == 0).then_some(vm)
    }

    /// Bytes read and written, summed over the block storage drivers.
    fn disk_bytes() -> Option<[u64; 2]> {
        let mut total = [0u64; 2];
        let mut any = false;
        for d in io::services(c"IOBlockStorageDriver") {
            let Some(stats) = d.prop(c"Statistics") else {
                continue;
            };
            let get = |k| cf::i64_of(cf::dict_get(stats.0, k));
            if let (Some(r), Some(w)) = (get(c"Bytes (Read)"), get(c"Bytes (Write)")) {
                total[0] += r.max(0) as u64;
                total[1] += w.max(0) as u64;
                any = true;
            }
        }
        any.then_some(total)
    }

    /// Bytes in and out over the interfaces that are up, from the routing sysctl's 64-bit
    /// counters (getifaddrs' if_data would wrap at 4 GB).
    fn net_bytes() -> Option<[u64; 2]> {
        let mut mib = [libc::CTL_NET, libc::PF_ROUTE, 0, 0, libc::NET_RT_IFLIST2, 0];
        let mut len = 0usize;
        let mut get = |buf: *mut libc::c_void, len: &mut usize| unsafe {
            libc::sysctl(
                mib.as_mut_ptr(),
                mib.len() as u32,
                buf,
                len,
                std::ptr::null_mut(),
                0,
            )
        };
        if get(std::ptr::null_mut(), &mut len) != 0 {
            return None;
        }
        let mut buf = vec![0u8; len + len / 8];
        len = buf.len();
        if get(buf.as_mut_ptr().cast(), &mut len) != 0 {
            return None;
        }
        super::parse_iflist2(&buf[..len])
    }

    pub fn counters() -> Counters {
        Counters {
            cores: core_ticks(),
            vm: vm_stats().map(|v| [v.pageins, v.pageouts, v.swapins, v.swapouts]),
            disk: disk_bytes(),
            net: net_bytes(),
        }
    }

    pub fn battery() -> Option<Battery> {
        let b = io::services(c"AppleSmartBattery").into_iter().next()?;
        // desktops have the service too, without a battery
        if b.flag(c"BatteryInstalled") == Some(false) {
            return None;
        }
        let max = b.int(c"MaxCapacity").filter(|m| *m > 0)?;
        let cur = b.int(c"CurrentCapacity")?;
        // Apple silicon reports percent in Max/CurrentCapacity and mAh in the Raw ones
        let full = b.int(c"AppleRawMaxCapacity").unwrap_or(max);
        let design = b.int(c"DesignCapacity").filter(|d| *d > 0);
        let power = b
            .int(c"Amperage")
            .zip(b.int(c"Voltage"))
            .map(|(a, v)| super::signed_ma(a).unsigned_abs() as f64 * v as f64 / 1e6);
        Some(Battery {
            percent: (cur as f64 / max as f64 * 100.0).clamp(0.0, 100.0),
            charging: b.flag(c"IsCharging").unwrap_or(false),
            cycles: b.int(c"CycleCount").and_then(|c| u32::try_from(c).ok()),
            health_percent: design.map(|d| full as f64 / d as f64 * 100.0),
            power_w: power,
            // 65535 means "still calculating"
            minutes_remaining: b
                .int(c"TimeRemaining")
                .filter(|m| (1..65535).contains(m))
                .map(|m| m as u32),
        })
    }

    /// What "available for important usage" counts beyond free blocks (purgeable space is
    /// in it), as Finder's "Available" does.
    fn important_capacity(path: &str) -> Option<u64> {
        use cf::Ref;
        #[link(name = "CoreFoundation", kind = "framework")]
        unsafe extern "C" {
            static kCFURLVolumeAvailableCapacityForImportantUsageKey: Ref;
            fn CFURLCreateFromFileSystemRepresentation(
                alloc: Ref,
                buf: *const u8,
                len: isize,
                is_dir: u8,
            ) -> Ref;
            fn CFURLCopyResourcePropertyForKey(
                url: Ref,
                key: Ref,
                value: *mut Ref,
                error: *mut Ref,
            ) -> u8;
        }
        let url = cf::Owned::new(unsafe {
            CFURLCreateFromFileSystemRepresentation(
                std::ptr::null(),
                path.as_ptr(),
                path.len() as isize,
                1,
            )
        })?;
        let mut value: Ref = std::ptr::null();
        let ok = unsafe {
            CFURLCopyResourcePropertyForKey(
                url.0,
                kCFURLVolumeAvailableCapacityForImportantUsageKey,
                &mut value,
                std::ptr::null_mut(),
            )
        };
        let value = cf::Owned::new(value);
        value
            .filter(|_| ok != 0)
            .and_then(|v| cf::i64_of(v.0))
            .map(|v| v.max(0) as u64)
    }

    /// Local Time Machine snapshots on the startup volume (cached 60 s: it spawns tmutil).
    fn snapshots() -> Option<u32> {
        static SLOT: Mutex<Option<(Instant, Option<u32>)>> = Mutex::new(None);
        cached(&SLOT, Duration::from_secs(60), || {
            let out = command_output("/usr/bin/tmutil", &["listlocalsnapshots", "/"])?;
            Some(super::count_snapshots(&String::from_utf8_lossy(&out)))
        })
    }

    /// The startup drive's SMART verdict (cached 5 min: it spawns diskutil).
    fn smart() -> Option<String> {
        static SLOT: Mutex<Option<(Instant, Option<String>)>> = Mutex::new(None);
        cached(&SLOT, Duration::from_secs(300), || {
            let out = command_output("/usr/sbin/diskutil", &["info", "-plist", "/"])?;
            let v = plist::Value::from_reader(std::io::Cursor::new(out)).ok()?;
            let s = v.as_dictionary()?.get("SMARTStatus")?.as_string()?;
            (!s.is_empty() && s != "Not Supported").then(|| s.to_string())
        })
    }

    /// The app bundle a process runs from, when its path says.
    pub fn app_of(pid: i32) -> Option<String> {
        app_bundle_name(pid_path(pid)?.to_str()?)
    }

    /// (pid, name, cpu time in ns, resident bytes) of every process we may inspect.
    pub fn processes() -> Vec<(i32, String, u64, u64)> {
        let mut tb = libc::mach_timebase_info { numer: 0, denom: 0 };
        unsafe { libc::mach_timebase_info(&mut tb) };
        let (numer, denom) = (tb.numer.max(1) as u128, tb.denom.max(1) as u128);

        let n = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
        if n <= 0 {
            return Vec::new();
        }
        let mut pids = vec![0i32; n as usize + 64];
        let n =
            unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), (pids.len() * 4) as c_int) };
        pids.truncate(n.max(0) as usize);

        let mut out = Vec::with_capacity(pids.len());
        for pid in pids {
            if pid <= 0 {
                continue;
            }
            let mut info: libc::proc_taskinfo = unsafe { std::mem::zeroed() };
            let size = std::mem::size_of::<libc::proc_taskinfo>() as c_int;
            let got = unsafe {
                libc::proc_pidinfo(
                    pid,
                    libc::PROC_PIDTASKINFO,
                    0,
                    (&mut info as *mut libc::proc_taskinfo).cast(),
                    size,
                )
            };
            if got != size {
                continue;
            }
            let mut name = [0u8; 256];
            let len = unsafe { libc::proc_name(pid, name.as_mut_ptr().cast(), name.len() as u32) };
            let name = String::from_utf8_lossy(&name[..len.max(0) as usize]).into_owned();
            let name = super::process_name(name, || pid_path(pid));
            // task times are Mach absolute time units (not ns on Apple Silicon)
            let ticks = info.pti_total_user as u128 + info.pti_total_system as u128;
            out.push((
                pid,
                name,
                (ticks * numer / denom) as u64,
                info.pti_resident_size,
            ));
        }
        out
    }
}

/// Readings only macOS has: nothing elsewhere.
#[cfg(not(target_os = "macos"))]
mod stub {
    use super::{Battery, Counters};
    pub fn counters() -> Counters {
        Counters::default()
    }
    pub fn core_kinds(n: usize) -> Vec<Option<String>> {
        vec![None; n]
    }
    pub fn gpu() -> Option<f64> {
        None
    }
    pub fn battery() -> Option<Battery> {
        None
    }
    pub fn app_of(_pid: i32) -> Option<String> {
        None
    }
}

#[cfg(windows)]
mod platform {
    pub use super::stub::*;
    use super::{Disk, Hardware, Memory, format_gb};
    use std::time::Duration;
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    use windows_sys::Win32::System::SystemInformation::{
        GetTickCount64, GlobalMemoryStatusEx, MEMORYSTATUSEX,
    };
    use windows_sys::Win32::System::Threading::GetSystemTimes;

    pub type CpuTicks = [u64; 3]; // idle, kernel (includes idle), user

    fn ft(f: FILETIME) -> u64 {
        (f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64
    }

    pub fn cpu_ticks() -> CpuTicks {
        let (mut idle, mut kernel, mut user) =
            unsafe { std::mem::zeroed::<(FILETIME, FILETIME, FILETIME)>() };
        if unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) } == 0 {
            return [0; 3];
        }
        [ft(idle), ft(kernel), ft(user)]
    }

    pub fn cpu_usage(a: &CpuTicks, b: &CpuTicks) -> f64 {
        let idle = b[0].wrapping_sub(a[0]);
        let total = b[1].wrapping_sub(a[1]) + b[2].wrapping_sub(a[2]);
        if total == 0 {
            0.0
        } else {
            (total - idle.min(total)) as f64 / total as f64 * 100.0
        }
    }

    pub fn loads() -> Option<[f64; 3]> {
        None
    }

    pub fn cpu_split(_: &CpuTicks, _: &CpuTicks) -> Option<(f64, f64)> {
        None
    }

    pub fn memory() -> Memory {
        let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        if unsafe { GlobalMemoryStatusEx(&mut m) } == 0 {
            return Memory::default();
        }
        let used = m.ullTotalPhys - m.ullAvailPhys;
        Memory {
            total: m.ullTotalPhys,
            used,
            used_percent: used as f64 / m.ullTotalPhys.max(1) as f64 * 100.0,
            free: m.ullAvailPhys,
            ..Default::default()
        }
    }

    pub fn disks() -> Vec<Disk> {
        let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into()) + "\\";
        let wide: Vec<u16> = drive.encode_utf16().chain([0]).collect();
        let (mut free, mut total, mut total_free) = (0u64, 0u64, 0u64);
        if unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, &mut total, &mut total_free) }
            == 0
        {
            return Vec::new();
        }
        let used = total - total_free;
        vec![Disk {
            mount: drive,
            total,
            used,
            used_percent: used as f64 / total.max(1) as f64 * 100.0,
            ..Default::default()
        }]
    }

    pub fn hardware() -> Hardware {
        Hardware {
            model: std::env::var("COMPUTERNAME").unwrap_or_default(),
            cpu_model: std::env::var("PROCESSOR_IDENTIFIER").unwrap_or_default(),
            total_ram: format_gb(memory().total),
            os_version: "Windows".into(),
        }
    }

    pub fn uptime() -> Option<Duration> {
        Some(Duration::from_millis(unsafe { GetTickCount64() }))
    }

    /// Bytes in the Recycle Bins of all drives.
    pub fn trash_size() -> Option<u64> {
        use windows_sys::Win32::UI::Shell::{SHQUERYRBINFO, SHQueryRecycleBinW};
        let mut info: SHQUERYRBINFO = unsafe { std::mem::zeroed() };
        info.cbSize = std::mem::size_of::<SHQUERYRBINFO>() as u32;
        (unsafe { SHQueryRecycleBinW(std::ptr::null(), &mut info) } == 0)
            .then_some(info.i64Size.max(0) as u64)
    }

    /// (pid, name, cpu time in ns, working set bytes) of the processes we may inspect.
    pub fn processes() -> Vec<(i32, String, u64, u64)> {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
            TH32CS_SNAPPROCESS,
        };
        use windows_sys::Win32::System::ProcessStatus::{
            K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
        };
        use windows_sys::Win32::System::Threading::{
            GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };

        let mut out = Vec::new();
        let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snap == INVALID_HANDLE_VALUE {
            return out;
        }
        let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut ok = unsafe { Process32FirstW(snap, &mut entry) };
        while ok != 0 {
            let pid = entry.th32ProcessID;
            let len = entry
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
            let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
            if !h.is_null() {
                let (mut created, mut exited, mut kernel, mut user) =
                    unsafe { std::mem::zeroed::<(FILETIME, FILETIME, FILETIME, FILETIME)>() };
                let mut mem: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
                mem.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
                let times = unsafe {
                    GetProcessTimes(h, &mut created, &mut exited, &mut kernel, &mut user)
                } != 0;
                let memory = unsafe { K32GetProcessMemoryInfo(h, &mut mem, mem.cb) } != 0;
                if times {
                    // FILETIME counts 100 ns
                    let cpu_ns = (ft(kernel) + ft(user)) * 100;
                    out.push((
                        pid as i32,
                        name,
                        cpu_ns,
                        if memory { mem.WorkingSetSize as u64 } else { 0 },
                    ));
                }
                unsafe { CloseHandle(h) };
            }
            ok = unsafe { Process32NextW(snap, &mut entry) };
        }
        unsafe { CloseHandle(snap) };
        out
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod platform {
    pub use super::stub::*;
    use super::{Disk, Hardware, Memory};
    use std::time::Duration;
    pub type CpuTicks = [u64; 1];
    pub fn cpu_ticks() -> CpuTicks {
        [0]
    }
    pub fn cpu_usage(_: &CpuTicks, _: &CpuTicks) -> f64 {
        0.0
    }
    pub fn loads() -> Option<[f64; 3]> {
        None
    }
    pub fn cpu_split(_: &CpuTicks, _: &CpuTicks) -> Option<(f64, f64)> {
        None
    }
    pub fn memory() -> Memory {
        Memory::default()
    }
    pub fn disks() -> Vec<Disk> {
        Vec::new()
    }
    pub fn hardware() -> Hardware {
        Hardware::default()
    }
    pub fn uptime() -> Option<Duration> {
        None
    }
    pub fn trash_size() -> Option<u64> {
        None
    }
    pub fn processes() -> Vec<(i32, String, u64, u64)> {
        Vec::new()
    }
}

#[cfg(test)]
mod name_tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn version_named_processes_take_their_folder_name() {
        let claude = || {
            Some(PathBuf::from(
                "/Users/a/.local/share/claude/versions/2.1.328",
            ))
        };
        assert_eq!(process_name("2.1.328".into(), claude), "claude");
        assert_eq!(process_name("Safari".into(), || unreachable!()), "Safari");
        assert_eq!(process_name("1.0".into(), || None), "1.0");
        assert!(!version_like("..."));
        assert!(!version_like("node22"));
    }
}

#[cfg(test)]
mod metric_tests {
    use super::*;

    #[test]
    fn rates() {
        assert_eq!(rate_at(&Some([10, 0]), &Some([30, 0]), 0, 2.0), Some(10.0));
        assert_eq!(rate_at(&Some([30]), &Some([10]), 0, 1.0), None); // went backwards
        assert_eq!(rate_at(&None, &Some([1]), 0, 1.0), None);
        assert_eq!(rate_at(&Some([1]), &Some([2]), 0, 0.0), None);
    }

    #[test]
    fn core_usage_handles_wrap_and_idle() {
        assert_eq!(core_usage(&[0, 0, 0, 0], &[25, 25, 50, 0]), 50.0);
        assert_eq!(core_usage(&[5; 4], &[5; 4]), 0.0);
        // user ticks wrapped past u32::MAX: 10 busy, 10 idle
        assert_eq!(core_usage(&[u32::MAX - 4, 0, 0, 0], &[5, 0, 10, 0]), 50.0);
    }

    #[test]
    fn compression() {
        assert_eq!(compression_ratio(300, 100), Some(3.0));
        assert_eq!(compression_ratio(0, 100), None);
        assert_eq!(compression_ratio(100, 0), None);
    }

    #[test]
    fn apps_group_by_outermost_bundle() {
        let chrome = "/Applications/Google Chrome.app/Contents/Frameworks/G.framework/Helpers/Google Chrome Helper.app/Contents/MacOS/Google Chrome Helper";
        assert_eq!(app_bundle_name(chrome).as_deref(), Some("Google Chrome"));
        assert_eq!(app_bundle_name("/usr/bin/ssh"), None);
        assert_eq!(app_bundle_name("/x/.app/y"), None);

        let rows = [
            ("Google Chrome", 10.0, 300u64),
            ("node", 1.0, 100),
            ("Google Chrome", 5.0, 200),
            ("Mail", 0.0, 50),
        ]
        .map(|(n, c, m)| (n.to_string(), c, m));
        let apps = group_apps(rows, 2);
        assert_eq!(apps.len(), 2);
        assert_eq!(
            (
                apps[0].name.as_str(),
                apps[0].processes,
                apps[0].cpu,
                apps[0].memory_bytes
            ),
            ("Google Chrome", 2, 15.0, 500)
        );
        assert_eq!(apps[1].name, "node");
    }

    #[test]
    fn iflist2_sums_up_non_loopback() {
        let rec = |flags: i32, i: u64, o: u64| {
            let mut m = vec![0u8; 160];
            m[..2].copy_from_slice(&160u16.to_ne_bytes());
            m[3] = 0x12;
            m[8..12].copy_from_slice(&flags.to_ne_bytes());
            m[96..104].copy_from_slice(&i.to_ne_bytes());
            m[104..112].copy_from_slice(&o.to_ne_bytes());
            m
        };
        let mut buf = rec(0x1, 100, 10); // up
        buf.extend(rec(0x9, 999, 999)); // loopback
        buf.extend(rec(0x0, 999, 999)); // down
        buf.extend(rec(0x1, 1 << 33, 5)); // up, beyond 32 bits
        assert_eq!(parse_iflist2(&buf), Some([100 + (1 << 33), 15]));
        assert_eq!(parse_iflist2(&[]), None);
    }

    #[test]
    fn battery_bits() {
        assert_eq!(signed_ma(4294966796), -500);
        assert_eq!(signed_ma(-500), -500);
        assert_eq!(signed_ma(1200), 1200);
        let out = "Snapshots for disk /:\ncom.apple.TimeMachine.2026-01-01-000000.local\ncom.apple.TimeMachine.2026-01-02-000000.local\n";
        assert_eq!(count_snapshots(out), 2);
    }
}
