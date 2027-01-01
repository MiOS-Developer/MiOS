// AI-hint: Test-only: the installed OBS (libobs and its PipeWire plugin) reads a synthetic camera, in a process of its own that writes no core dump and keeps no picture. OBS copies packed BGRA frames and not portrait NV12 ones.
// AI-related: src/mios-rdp-server/crates/mios-rdp-server/src/remote_camera.rs, src/mios-rs/mios-tests/src/remote_desktop_streaming/real_camera.rs, usr/share/doc/mios/remote-camera.md
#![allow(unsafe_code)]
use serde_json::json;
use std::{
    collections::{hash_map::DefaultHasher, HashSet},
    ffi::{c_char, c_int, c_void, CStr, CString},
    hash::{Hash, Hasher},
    process::{Command, Stdio},
    ptr::{null, null_mut},
    time::{Duration, Instant},
};

const CAMERA: &str = "MIOS_RDP_CAMERA_TEST_OBS_CAMERA";
const DONE: &str = "MIOS_OBS_NATIVE_CONSUMER";

/// A program that reads twelve different frames of a camera through OBS; it says DONE and succeeds once it has.
pub fn reader(camera: &str, format: &str, (width, height): (u32, u32)) -> Command {
    let test = concat!(module_path!(), "::a_camera_in_obs").split_once("::").unwrap().1;
    let mut program = Command::new(std::env::current_exe().unwrap());
    program.args(["--ignored", "--exact", test, "--nocapture"]);
    program.env(CAMERA, format!("{camera} {format} {width} {height}"));
    program
}
pub fn read(out: &[u8]) -> bool {
    String::from_utf8_lossy(out).contains(DONE)
}

/// obs_video_info of obs.h.
#[repr(C)]
struct VideoInfo {
    graphics: *const c_char,
    fps: [u32; 2],
    base: [u32; 2],
    output: [u32; 2],
    format: c_int,
    adapter: u32,
    gpu_conversion: bool,
    colorspace: c_int,
    range: c_int,
    scale: c_int,
}
/// The start of obs_source_frame.
#[repr(C)]
struct Frame {
    data: [*const u8; 8],
    line: [u32; 8],
    width: u32,
    height: u32,
}

fn open(library: &CStr) -> *mut c_void {
    // SAFETY: the name is a C string; the libraries stay loaded until the process ends.
    let library_ = unsafe { libc::dlopen(library.as_ptr(), libc::RTLD_NOW | libc::RTLD_GLOBAL) };
    assert!(!library_.is_null(), "{library:?} is not installed");
    library_
}
/// A function of a C library with the given type, to be used in an unsafe block.
macro_rules! from {
    ($library:expr, $name:literal, fn($($argument:ty),*) $(-> $result:ty)?) => {{
        let found = libc::dlsym($library, $name.as_ptr());
        assert!(!found.is_null(), "{:?}", $name);
        std::mem::transmute::<*mut c_void, unsafe extern "C" fn($($argument),*) $(-> $result)?>(found)
    }};
}

#[test]
#[ignore = "the program that `reader` starts"]
fn a_camera_in_obs() {
    type Any = *mut c_void;
    type Text = *const c_char;
    let camera = std::env::var(CAMERA).expect(CAMERA);
    let [name, format, width, height] = camera.split(' ').collect::<Vec<_>>().try_into().unwrap();
    let (width, height): (u32, u32) = (width.parse().unwrap(), height.parse().unwrap());
    let packed = format == "BGRA";
    let library = |name: &str| std::env::var(name).ok().map(|path| CString::new(path).unwrap());
    let obs = open(&library("MIOS_RDP_CAMERA_TEST_OBS_LIBRARY").unwrap_or(c"libobs.so.30".into()));
    let glib = open(c"libglib-2.0.so.0");
    let wayland = open(c"libwayland-client.so.0");
    let plugins = std::env::var("MIOS_RDP_CAMERA_TEST_OBS_PLUGINS").unwrap_or("/usr/lib64/obs-plugins".into());
    let plugin = CString::new(format!("{plugins}/linux-pipewire.so")).unwrap();
    let graphics = library("MIOS_RDP_CAMERA_TEST_OBS_GRAPHICS").unwrap_or(c"/usr/lib64/libobs-opengl.so.30".into());
    let settings = json!({"device_id": name, "format": json!({
        "encoded": false, "video_format": if packed { 12 } else { 23 }, "width": width, "height": height,
    }).to_string()});
    let settings = CString::new(settings.to_string()).unwrap();
    let mut frames = HashSet::new();
    // SAFETY: the types are those of OBS's, GLib's and Wayland's public headers, every pointer comes from them or
    // outlives the call, and a frame is read only between getting and releasing it.
    unsafe {
        let none = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        assert_eq!(libc::setrlimit(libc::RLIMIT_CORE, &none), 0);
        let display = from!(wayland, c"wl_display_connect", fn(Text) -> Any)(null());
        assert!(!display.is_null(), "no Wayland display");
        from!(obs, c"obs_set_nix_platform", fn(c_int))(2);
        from!(obs, c"obs_set_nix_platform_display", fn(Any))(display);
        assert!(from!(obs, c"obs_startup", fn(Text, Text, Any) -> bool)(c"en-US".as_ptr(), null(), null_mut()));
        let video = VideoInfo {
            graphics: graphics.as_ptr(), fps: [30, 1], base: [320, 240], output: [320, 240], format: 7,
            adapter: 0, gpu_conversion: false, colorspace: 3, range: 2, scale: 0,
        };
        assert_eq!(from!(obs, c"obs_reset_video", fn(*const VideoInfo) -> c_int)(&video), 0);
        let (mut module, own) = (null_mut(), c"/usr/share/obs/obs-plugins/linux-pipewire");
        let open_module = from!(obs, c"obs_open_module", fn(*mut Any, Text, Text) -> c_int);
        assert_eq!(open_module(&mut module, plugin.as_ptr(), own.as_ptr()), 0);
        assert!(from!(obs, c"obs_init_module", fn(Any) -> bool)(module));
        from!(obs, c"obs_post_load_modules", fn())();
        let settings = from!(obs, c"obs_data_create_from_json", fn(Text) -> Any)(settings.as_ptr());
        let source = from!(obs, c"obs_source_create_private", fn(Text, Text, Any) -> Any)(
            c"pipewire-camera-source".as_ptr(), c"MiOS synthetic camera".as_ptr(), settings,
        );
        assert!(!source.is_null());
        from!(obs, c"obs_data_release", fn(Any))(settings);
        from!(obs, c"obs_source_inc_showing", fn(Any))(source);
        let iterate = from!(glib, c"g_main_context_iteration", fn(Any, c_int) -> c_int);
        let get = from!(obs, c"obs_source_get_frame", fn(Any) -> *mut Frame);
        let release = from!(obs, c"obs_source_release_frame", fn(Any, *mut Frame));
        let deadline = Instant::now() + Duration::from_secs(8);
        while frames.len() < 12 && Instant::now() < deadline {
            (0..20).take_while(|_| iterate(null_mut(), 0) != 0).for_each(drop);
            if let Some(frame) = get(source).as_ref() {
                assert_eq!((frame.width, frame.height), (width, height));
                // This plugin leaves the times at zero, so the pixels tell the frames apart.
                if packed {
                    assert!(frame.line[0] == width * 4 && !frame.data[0].is_null());
                    let mut pixels = DefaultHasher::new();
                    std::slice::from_raw_parts(frame.data[0], (width * height * 4) as usize).hash(&mut pixels);
                    frames.insert(pixels.finish());
                }
                release(source, std::ptr::from_ref(frame).cast_mut());
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(frames.len() >= 12, "OBS got {} different frames", frames.len());
        println!("{DONE} {format} {width}x{height}");
        from!(obs, c"obs_source_dec_showing", fn(Any))(source);
        from!(obs, c"obs_source_release", fn(Any))(source);
        from!(obs, c"obs_shutdown", fn())();
        from!(wayland, c"wl_display_disconnect", fn(Any))(display);
    }
}

#[test]
#[ignore = "needs the desktop session, OBS and GStreamer: MIOS_RDP_CAMERA_LIVE=1"]
fn obs_copies_packed_frames_of_a_portrait_camera_only() {
    assert_eq!(std::env::var("MIOS_RDP_CAMERA_LIVE").as_deref(), Ok("1"), "an explicit opt-in is required");
    for format in ["NV12", "BGRA"] {
        let name = format!("mios-obs-synthetic-{}-{format}", std::process::id());
        let mut camera = Command::new("gst-launch-1.0")
            .args(["-q", "videotestsrc", "is-live=true", "pattern=ball", "!"])
            .arg(format!("video/x-raw,format={format},width=720,height=1280,framerate=30/1"))
            .args(["!", "pipewiresink", "mode=provide", "sync=false", "async=false"])
            .arg(format!("stream-properties=props,node.name=(string){name},node.description=(string)Test-Camera,media.class=(string)Video/Source,media.role=(string)Camera"))
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_millis(300));
        let seen = reader(&name, format, (720, 1280)).output().unwrap();
        let _ = camera.kill();
        let _ = camera.wait();
        let text = String::from_utf8_lossy(&seen.stderr);
        assert_eq!((seen.status.success(), read(&seen.stdout)), (format == "BGRA", format == "BGRA"), "{format}: {text}");
    }
}
