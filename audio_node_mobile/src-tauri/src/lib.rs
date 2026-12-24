// audio_node_mobile/src-tauri/src/lib.rs
// NOTE: `windows_subsystem` is intentionally NOT set here — this crate targets Android.

#[cfg(not(target_os = "android"))]
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
#[cfg(not(target_os = "android"))]
use cpal::SampleFormat;
use crossbeam_channel::{bounded, Receiver};
#[cfg(target_os = "android")]
use oboe::{
    AudioOutputCallback, AudioOutputStreamSafe, AudioStream, AudioStreamBase, AudioStreamBuilder,
    AudioStreamSafe, ContentType, DataCallbackResult, Error as OboeError, PerformanceMode,
    SampleRateConversionQuality, SharingMode, Stereo, StreamState, Usage,
};
use serde::Serialize;
use std::collections::VecDeque;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
#[cfg(target_os = "android")]
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{command, AppHandle, Emitter, Manager, State};
use tokio::net::UdpSocket;
use tokio::time::timeout;

use sync_audio_engine::clock::{ClockState, MonoClock};
use sync_audio_engine::fec::FecReceiver;
use sync_audio_engine::net::{
    bind_reuse_udp_socket, tune_std_udp_socket, tune_tokio_udp_socket, DSCP_EF_TOS,
};
use sync_audio_engine::playout::PlayoutEngine;
use sync_audio_engine::protocol::{AudioPacket, DecodedAudioFrame, SyncPing, SyncPong};

#[derive(Clone, Serialize)]
struct SyncTelemetry {
    status: String,
    alpha: f64,
    theta: f64,
    latency: f64,
    buffer_ms: f64,
    drops_recovered: u32,
    rms: f32,
}

struct SessionControl {
    active_cancel: Option<Arc<AtomicBool>>,
    is_connecting: bool,
    is_connected: bool,
}

struct AppState {
    session: Mutex<SessionControl>,
}

struct NodeStats {
    client_id: u64,
    underruns: AtomicU32,
    drops_recovered: AtomicU32,
    drops_unrecovered: AtomicU32,
    queue_headroom_us: AtomicI32,
    playout_buffer_us: AtomicU32,
    rms_bits: AtomicU32,
}

struct ConnectGuard {
    session_flag: Arc<AtomicBool>,
    app_handle: AppHandle,
    defused: bool,
}

impl Drop for ConnectGuard {
    fn drop(&mut self) {
        if !self.defused {
            self.session_flag.store(false, Ordering::Release);
            if let Some(state) = self.app_handle.try_state::<AppState>() {
                let mut ctrl = state.session.lock().unwrap();
                if ctrl
                    .active_cancel
                    .as_ref()
                    .is_some_and(|f| Arc::ptr_eq(f, &self.session_flag))
                {
                    ctrl.active_cancel = None;
                    ctrl.is_connecting = false;
                    ctrl.is_connected = false;
                }
            }
            clear_active_session_if_matches(&self.session_flag);
            release_android_sync_locks();
            let _ = self.app_handle.emit("connection-state", false);
        }
    }
}

/// Smooth hardware DAC latency estimator that eliminates Oboe AAudio MMAP DMA timestamp sawtooth
/// (~1.9 ms quantization swings) before locking initial playback phase.
#[cfg(any(target_os = "android", test))]
struct HwLatencyFilter {
    warmup_samples_us: Vec<f64>,
    warmup_callbacks: u32,
    settled: bool,
    from_seed: bool,
    diverge_streak: u32,
    estimate_us: f64,
}

#[cfg(any(target_os = "android", test))]
impl HwLatencyFilter {
    fn new(default_us: f64) -> Self {
        Self {
            warmup_samples_us: Vec::with_capacity(16),
            warmup_callbacks: 0,
            settled: false,
            from_seed: false,
            diverge_streak: 0,
            estimate_us: default_us,
        }
    }

    fn from_settled_seed(seed_us: f64) -> Self {
        Self {
            warmup_samples_us: Vec::new(),
            warmup_callbacks: 0,
            settled: true,
            from_seed: true,
            diverge_streak: 0,
            estimate_us: seed_us.clamp(1_000.0, 500_000.0),
        }
    }

    fn update(&mut self, measured_ms: Option<f64>, fallback_buf_frames: i32, rate: i32) -> Option<f64> {
        if let Some(ms) = measured_ms.filter(|ms| ms.is_finite() && (0.0..=500.0).contains(ms)) {
            let measured_us = ms * 1000.0;
            if !self.settled {
                self.warmup_samples_us.push(measured_us);
                if self.warmup_samples_us.len() >= 16 {
                    self.warmup_samples_us
                        .sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                    let mid = &self.warmup_samples_us[2..14];
                    self.estimate_us = mid.iter().sum::<f64>() / mid.len() as f64;
                    self.settled = true;
                    return Some(self.estimate_us);
                }
                return None;
            }

            if self.from_seed && (measured_us - self.estimate_us).abs() > 8_000.0 {
                self.diverge_streak += 1;
                if self.diverge_streak >= 6 {
                    // Reopened onto a different audio route (e.g., speaker <-> Bluetooth).
                    self.estimate_us = self.estimate_us * 0.75 + measured_us * 0.25;
                } else {
                    self.estimate_us = self.estimate_us * 0.9995 + measured_us * 0.0005;
                }
            } else {
                self.diverge_streak = 0;
                self.estimate_us = self.estimate_us * 0.9995 + measured_us * 0.0005;
            }
            return Some(self.estimate_us);
        }

        self.warmup_callbacks += 1;
        if self.settled {
            Some(self.estimate_us)
        } else if self.warmup_callbacks >= 36 {
            let r = rate.max(8000) as f64;
            let buf = fallback_buf_frames.max(256) as f64;
            self.estimate_us = ((buf / r) * 1_000_000.0 + 15_000.0).clamp(12_000.0, 200_000.0);
            self.settled = true;
            Some(self.estimate_us)
        } else {
            None
        }
    }
}

/// Inverse-RTT-squared weighted centroid & linear regression over lowest-RTT cleaned samples.
/// Returns `(w_mean_x, w_mean_y, slope_m)`.
fn weighted_ols(clean: &[(f64, f64, f64)], allow_slope: bool) -> (f64, f64, f64) {
    let mut sum_w = 0.0_f64;
    let mut sum_wx = 0.0_f64;
    let mut sum_wy = 0.0_f64;

    for &(rtt_us, x, y) in clean {
        let rtt_ms = (rtt_us * 1e-3).max(0.2);
        let w = 1.0 / ((rtt_ms + 1.0) * (rtt_ms + 1.0));
        sum_w += w;
        sum_wx += w * x;
        sum_wy += w * y;
    }

    if sum_w <= 1e-12 {
        return (0.0, 0.0, 0.0);
    }

    let mean_x = sum_wx / sum_w;
    let mean_y = sum_wy / sum_w;

    if !allow_slope {
        return (mean_x, mean_y, 0.0);
    }

    let mut sum_wxx = 0.0_f64;
    let mut sum_wxy = 0.0_f64;
    for &(rtt_us, x, y) in clean {
        let rtt_ms = (rtt_us * 1e-3).max(0.2);
        let w = 1.0 / ((rtt_ms + 1.0) * (rtt_ms + 1.0));
        let cx = x - mean_x;
        let cy = y - mean_y;
        sum_wxx += w * cx * cx;
        sum_wxy += w * cx * cy;
    }

    let m = if sum_wxx > 1e-3 {
        (sum_wxy / sum_wxx).clamp(-0.0003, 0.0003)
    } else {
        0.0
    };
    (mean_x, mean_y, m)
}

fn compute_v4_broadcast_and_gateway(ip: Ipv4Addr, prefix_len: u8) -> (Ipv4Addr, Ipv4Addr) {
    let ip_u32 = u32::from(ip);
    let mask = if prefix_len == 0 || prefix_len > 32 {
        0xFFFF_FF00u32
    } else if prefix_len == 32 {
        0xFFFF_FFFFu32
    } else {
        !0u32 << (32 - prefix_len)
    };
    let net = ip_u32 & mask;
    let bcast = net | !mask;
    let gw = if prefix_len >= 31 { net } else { net | 1 };
    (Ipv4Addr::from(bcast), Ipv4Addr::from(gw))
}

#[cfg(target_os = "android")]
mod android_bridge {
    use super::{compute_v4_broadcast_and_gateway, AppState, SyncTelemetry};
    use jni::objects::{GlobalRef, JClass, JObject, JString, JValue};
    use jni::sys::jint;
    use jni::{JNIEnv, JavaVM};
    use std::net::Ipv4Addr;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use tauri::{AppHandle, Emitter, Manager};

    struct HeldLocks {
        wake_lock: Option<GlobalRef>,
        wifi_lock: Option<GlobalRef>,
        mcast_lock: Option<GlobalRef>,
    }

    static HELD_LOCKS: Mutex<Option<HeldLocks>> = Mutex::new(None);
    static FGS_STARTED: AtomicBool = AtomicBool::new(false);
    pub static AUDIO_MUTED_BY_FOCUS: AtomicBool = AtomicBool::new(false);
    pub static AUDIO_DUCKED_BY_FOCUS: AtomicBool = AtomicBool::new(false);
    static ACTIVE_SESSION: Mutex<Option<(Arc<AtomicBool>, AppHandle)>> = Mutex::new(None);

    pub fn set_active_session(flag: Arc<AtomicBool>, app: AppHandle) {
        *ACTIVE_SESSION.lock().unwrap() = Some((flag, app));
    }

    pub fn clear_active_session_if_matches(flag: &Arc<AtomicBool>) {
        let mut slot = ACTIVE_SESSION.lock().unwrap();
        if slot.as_ref().is_some_and(|(f, _)| Arc::ptr_eq(f, flag)) {
            *slot = None;
        }
    }

    fn jni_clear_err(env: &mut JNIEnv<'_>, label: &str) {
        if env.exception_check().unwrap_or(false) {
            eprintln!("ANDROID JNI exception at {}", label);
            let _ = env.exception_describe();
            let _ = env.exception_clear();
        }
    }

    fn release_held_locks_only(env: &mut JNIEnv<'_>) {
        let Some(held) = HELD_LOCKS.lock().unwrap().take() else {
            return;
        };
        for opt in [&held.mcast_lock, &held.wifi_lock, &held.wake_lock] {
            if let Some(ref g) = opt {
                if let Ok(is_held) =
                    env.call_method(g.as_obj(), "isHeld", "()Z", &[]).and_then(|v| v.z())
                {
                    if is_held {
                        let _ = env.call_method(g.as_obj(), "release", "()V", &[]);
                    }
                }
                jni_clear_err(env, "releaseSyncLock");
            }
        }
    }

    pub fn acquire_sync_locks() {
        let ctx_info = ndk_context::android_context();
        if ctx_info.vm().is_null() || ctx_info.context().is_null() {
            eprintln!("ANDROID LOCKS: missing ndk_context");
            return;
        }
        let Ok(vm) = (unsafe { JavaVM::from_raw(ctx_info.vm().cast()) }) else {
            return;
        };
        let Ok(mut env) = vm.attach_current_thread() else {
            return;
        };

        // Release any prior locks before acquiring fresh ones so rapid reconnects never leak.
        release_held_locks_only(&mut env);

        let raw_ctx = unsafe { JObject::from_raw(ctx_info.context().cast()) };
        let app_ctx_res = env.call_method(
            &raw_ctx,
            "getApplicationContext",
            "()Landroid/content/Context;",
            &[],
        );
        std::mem::forget(raw_ctx);

        let app_ctx = match app_ctx_res {
            Ok(v) => match v.l() {
                Ok(obj) if !obj.is_null() => obj,
                _ => {
                    jni_clear_err(&mut env, "getApplicationContext");
                    return;
                }
            },
            Err(_) => {
                jni_clear_err(&mut env, "getApplicationContext call");
                return;
            }
        };

        let sdk_int = env
            .get_static_field("android/os/Build$VERSION", "SDK_INT", "I")
            .and_then(|v| v.i())
            .unwrap_or(28);

        let mut wake_ref: Option<GlobalRef> = None;
        let mut wifi_ref: Option<GlobalRef> = None;
        let mut mcast_ref: Option<GlobalRef> = None;

        // 1. PARTIAL_WAKE_LOCK via PowerManager (indefinite until explicitly released)
        if let Ok(svc_name) = env.new_string("power") {
            if let Ok(pm_val) = env.call_method(
                &app_ctx,
                "getSystemService",
                "(Ljava/lang/String;)Ljava/lang/Object;",
                &[JValue::Object(&svc_name)],
            ) {
                if let Ok(pm) = pm_val.l() {
                    if !pm.is_null() {
                        if let Ok(tag) = env.new_string("AudioSync:SyncWakeLock") {
                            if let Ok(wl_val) = env.call_method(
                                &pm,
                                "newWakeLock",
                                "(ILjava/lang/String;)Landroid/os/PowerManager$WakeLock;",
                                &[JValue::Int(1), JValue::Object(&tag)],
                            ) {
                                if let Ok(wl) = wl_val.l() {
                                    if !wl.is_null() {
                                        let _ = env.call_method(
                                            &wl,
                                            "setReferenceCounted",
                                            "(Z)V",
                                            &[JValue::Bool(0)],
                                        );
                                        let _ = env.call_method(&wl, "acquire", "()V", &[]);
                                        if let Ok(g) = env.new_global_ref(&wl) {
                                            wake_ref = Some(g);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        jni_clear_err(&mut env, "PowerManager");

        // 2. WifiLock (WIFI_MODE_FULL_LOW_LATENCY = 4 on API 29+, HIGH_PERF = 3 older) + MulticastLock
        if let Ok(svc_name) = env.new_string("wifi") {
            if let Ok(wm_val) = env.call_method(
                &app_ctx,
                "getSystemService",
                "(Ljava/lang/String;)Ljava/lang/Object;",
                &[JValue::Object(&svc_name)],
            ) {
                if let Ok(wm) = wm_val.l() {
                    if !wm.is_null() {
                        let mode = if sdk_int >= 29 { 4 } else { 3 };
                        if let Ok(tag) = env.new_string("AudioSync:LowLatencyWifi") {
                            if let Ok(wfl_val) = env.call_method(
                                &wm,
                                "createWifiLock",
                                "(ILjava/lang/String;)Landroid/net/wifi/WifiManager$WifiLock;",
                                &[JValue::Int(mode), JValue::Object(&tag)],
                            ) {
                                if let Ok(wfl) = wfl_val.l() {
                                    if !wfl.is_null() {
                                        let _ = env.call_method(
                                            &wfl,
                                            "setReferenceCounted",
                                            "(Z)V",
                                            &[JValue::Bool(0)],
                                        );
                                        let _ = env.call_method(&wfl, "acquire", "()V", &[]);
                                        if let Ok(g) = env.new_global_ref(&wfl) {
                                            wifi_ref = Some(g);
                                        }
                                    }
                                }
                            }
                        }
                        if let Ok(mtag) = env.new_string("AudioSync:MulticastDiscovery") {
                            if let Ok(ml_val) = env.call_method(
                                &wm,
                                "createMulticastLock",
                                "(Ljava/lang/String;)Landroid/net/wifi/WifiManager$MulticastLock;",
                                &[JValue::Object(&mtag)],
                            ) {
                                if let Ok(ml) = ml_val.l() {
                                    if !ml.is_null() {
                                        let _ = env.call_method(
                                            &ml,
                                            "setReferenceCounted",
                                            "(Z)V",
                                            &[JValue::Bool(0)],
                                        );
                                        let _ = env.call_method(&ml, "acquire", "()V", &[]);
                                        if let Ok(g) = env.new_global_ref(&ml) {
                                            mcast_ref = Some(g);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        jni_clear_err(&mut env, "WifiManager");

        eprintln!(
            "ANDROID LOCKS: sdk={} wake={} wifi={} mcast={}",
            sdk_int,
            wake_ref.is_some(),
            wifi_ref.is_some(),
            mcast_ref.is_some()
        );

        *HELD_LOCKS.lock().unwrap() = Some(HeldLocks {
            wake_lock: wake_ref,
            wifi_lock: wifi_ref,
            mcast_lock: mcast_ref,
        });
    }

    pub fn start_foreground_service() {
        let ctx_info = ndk_context::android_context();
        if ctx_info.vm().is_null() || ctx_info.context().is_null() {
            return;
        }
        let Ok(vm) = (unsafe { JavaVM::from_raw(ctx_info.vm().cast()) }) else {
            return;
        };
        let Ok(mut env) = vm.attach_current_thread() else {
            return;
        };

        let raw_ctx = unsafe { JObject::from_raw(ctx_info.context().cast()) };
        let app_ctx_res = env.call_method(
            &raw_ctx,
            "getApplicationContext",
            "()Landroid/content/Context;",
            &[],
        );
        std::mem::forget(raw_ctx);

        if let Ok(Ok(app_ctx)) = app_ctx_res.map(|v| v.l()) {
            if !app_ctx.is_null() {
                FGS_STARTED.store(true, Ordering::Release);
                let _ = env.call_static_method(
                    "com/parth/audionode/SyncForegroundService",
                    "start",
                    "(Landroid/content/Context;)V",
                    &[JValue::Object(&app_ctx)],
                );
                jni_clear_err(&mut env, "SyncForegroundService.start");
            }
        } else {
            jni_clear_err(&mut env, "SyncForegroundService.start getApplicationContext");
        }
    }

    pub fn release_sync_locks() {
        let ctx_info = ndk_context::android_context();
        if ctx_info.vm().is_null() {
            let _ = HELD_LOCKS.lock().unwrap().take();
            return;
        }
        let Ok(vm) = (unsafe { JavaVM::from_raw(ctx_info.vm().cast()) }) else {
            let _ = HELD_LOCKS.lock().unwrap().take();
            return;
        };
        let Ok(mut env) = vm.attach_current_thread() else {
            let _ = HELD_LOCKS.lock().unwrap().take();
            return;
        };

        if FGS_STARTED.swap(false, Ordering::AcqRel) && !ctx_info.context().is_null() {
            let raw_ctx = unsafe { JObject::from_raw(ctx_info.context().cast()) };
            if let Ok(app_val) = env.call_method(
                &raw_ctx,
                "getApplicationContext",
                "()Landroid/content/Context;",
                &[],
            ) {
                if let Ok(app_ctx) = app_val.l() {
                    if !app_ctx.is_null() {
                        let _ = env.call_static_method(
                            "com/parth/audionode/SyncForegroundService",
                            "stop",
                            "(Landroid/content/Context;)V",
                            &[JValue::Object(&app_ctx)],
                        );
                    }
                }
            }
            std::mem::forget(raw_ctx);
            jni_clear_err(&mut env, "SyncForegroundService.stop");
        }

        release_held_locks_only(&mut env);
    }

    fn stop_active_session_from_system(reason: &str) {
        let active = ACTIVE_SESSION.lock().unwrap().take();
        if let Some((flag, app)) = active {
            flag.store(false, Ordering::Release);
            if let Some(state) = app.try_state::<AppState>() {
                let mut ctrl = state.session.lock().unwrap();
                if ctrl
                    .active_cancel
                    .as_ref()
                    .is_some_and(|f| Arc::ptr_eq(f, &flag))
                {
                    ctrl.active_cancel = None;
                    ctrl.is_connecting = false;
                    ctrl.is_connected = false;
                }
            }
            release_sync_locks();
            let _ = app.emit("connection-state", false);
            let _ = app.emit(
                "sync-update",
                SyncTelemetry {
                    status: reason.to_string(),
                    alpha: 1.0,
                    theta: 0.0,
                    latency: 0.0,
                    buffer_ms: 100.0,
                    drops_recovered: 0,
                    rms: 0.0,
                },
            );
        } else {
            release_sync_locks();
        }
    }

    #[no_mangle]
    pub extern "system" fn Java_com_parth_audionode_SyncForegroundService_nativeOnAudioFocusChange(
        _env: JNIEnv,
        _class: JClass,
        focus_change: jint,
    ) {
        match focus_change {
            1 => {
                // AUDIOFOCUS_GAIN
                AUDIO_MUTED_BY_FOCUS.store(false, Ordering::Release);
                AUDIO_DUCKED_BY_FOCUS.store(false, Ordering::Release);
            }
            -3 => {
                // AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK
                AUDIO_DUCKED_BY_FOCUS.store(true, Ordering::Release);
            }
            -2 => {
                // AUDIOFOCUS_LOSS_TRANSIENT
                AUDIO_MUTED_BY_FOCUS.store(true, Ordering::Release);
            }
            -1 => {
                // AUDIOFOCUS_LOSS
                AUDIO_MUTED_BY_FOCUS.store(true, Ordering::Release);
                stop_active_session_from_system("Paused: Another app took audio focus");
            }
            _ => {}
        }
    }

    #[no_mangle]
    pub extern "system" fn Java_com_parth_audionode_SyncForegroundService_nativeOnBecomingNoisy(
        _env: JNIEnv,
        _class: JClass,
    ) {
        AUDIO_MUTED_BY_FOCUS.store(true, Ordering::Release);
        stop_active_session_from_system("Paused: Headphones unplugged");
    }

    /// Enumerates all non-cellular IPv4 LAN / Wi-Fi / SoftAP Hotspot / USB-tether discovery targets
    /// using `InterfaceAddress.getBroadcast()` + prefix length (`/16`, `/22`, `/23`, `/24`, `/25`).
    pub fn get_lan_broadcast_targets() -> Vec<String> {
        let mut out = Vec::new();
        let ctx_info = ndk_context::android_context();
        if ctx_info.vm().is_null() {
            return out;
        }
        let Ok(vm) = (unsafe { JavaVM::from_raw(ctx_info.vm().cast()) }) else {
            return out;
        };
        let Ok(mut env) = vm.attach_current_thread() else {
            return out;
        };

        let Ok(ifaces_val) = env.call_static_method(
            "java/net/NetworkInterface",
            "getNetworkInterfaces",
            "()Ljava/util/Enumeration;",
            &[],
        ) else {
            jni_clear_err(&mut env, "getNetworkInterfaces");
            return out;
        };
        let Ok(enum_obj) = ifaces_val.l() else {
            return out;
        };
        if enum_obj.is_null() {
            return out;
        }

        while env
            .call_method(&enum_obj, "hasMoreElements", "()Z", &[])
            .and_then(|v| v.z())
            .unwrap_or(false)
        {
            let Ok(nif) = env
                .call_method(&enum_obj, "nextElement", "()Ljava/lang/Object;", &[])
                .and_then(|v| v.l())
            else {
                break;
            };

            let is_up = env
                .call_method(&nif, "isUp", "()Z", &[])
                .and_then(|v| v.z())
                .unwrap_or(false);
            let is_loop = env
                .call_method(&nif, "isLoopback", "()Z", &[])
                .and_then(|v| v.z())
                .unwrap_or(true);
            let is_p2p = env
                .call_method(&nif, "isPointToPoint", "()Z", &[])
                .and_then(|v| v.z())
                .unwrap_or(false);
            if !is_up || is_loop || is_p2p {
                continue;
            }

            let iface_name: String = env
                .call_method(&nif, "getName", "()Ljava/lang/String;", &[])
                .and_then(|v| v.l())
                .ok()
                .and_then(|obj| {
                    let jstr: JString = obj.into();
                    let s: Option<String> = env.get_string(&jstr).ok().map(Into::into);
                    s
                })
                .unwrap_or_default()
                .to_lowercase();

            if iface_name.starts_with("rmnet")
                || iface_name.starts_with("ccmni")
                || iface_name.starts_with("pdp")
            {
                continue;
            }

            let Ok(if_addrs) = env
                .call_method(&nif, "getInterfaceAddresses", "()Ljava/util/List;", &[])
                .and_then(|v| v.l())
            else {
                continue;
            };
            let len = env
                .call_method(&if_addrs, "size", "()I", &[])
                .and_then(|v| v.i())
                .unwrap_or(0);

            for i in 0..len {
                let Ok(if_addr) = env
                    .call_method(&if_addrs, "get", "(I)Ljava/lang/Object;", &[JValue::Int(i)])
                    .and_then(|v| v.l())
                else {
                    continue;
                };
                let Ok(addr) = env
                    .call_method(&if_addr, "getAddress", "()Ljava/net/InetAddress;", &[])
                    .and_then(|v| v.l())
                else {
                    continue;
                };
                if !env.is_instance_of(&addr, "java/net/Inet4Address").unwrap_or(false) {
                    continue;
                }
                let host: Option<String> = env
                    .call_method(&addr, "getHostAddress", "()Ljava/lang/String;", &[])
                    .and_then(|v| v.l())
                    .ok()
                    .and_then(|obj| {
                        let jstr: JString = obj.into();
                        let s: Option<String> = env.get_string(&jstr).ok().map(Into::into);
                        s
                    });
                let Some(ip_str) = host else { continue };
                let Ok(v4) = ip_str.parse::<Ipv4Addr>() else {
                    continue;
                };
                let [a, b, _, _] = v4.octets();
                if v4.is_loopback() || (a == 169 && b == 254) {
                    continue;
                }

                // Prefer real OS-reported directed broadcast from InterfaceAddress.getBroadcast()
                if let Ok(bcast_obj) = env
                    .call_method(&if_addr, "getBroadcast", "()Ljava/net/InetAddress;", &[])
                    .and_then(|v| v.l())
                {
                    if !bcast_obj.is_null()
                        && env
                            .is_instance_of(&bcast_obj, "java/net/Inet4Address")
                            .unwrap_or(false)
                    {
                        let bcast_host: Option<String> = env
                            .call_method(&bcast_obj, "getHostAddress", "()Ljava/lang/String;", &[])
                            .and_then(|v| v.l())
                            .ok()
                            .and_then(|obj| {
                                let jstr: JString = obj.into();
                                let s: Option<String> = env.get_string(&jstr).ok().map(Into::into);
                                s
                            });
                        if let Some(b_str) = bcast_host {
                            if let Ok(b_ip) = b_str.parse::<Ipv4Addr>() {
                                if !b_ip.is_loopback() && !b_ip.is_unspecified() {
                                    let target = format!("{b_ip}:8080");
                                    if !out.contains(&target) {
                                        out.push(target);
                                    }
                                }
                            }
                        }
                    }
                }

                let prefix_len = env
                    .call_method(&if_addr, "getNetworkPrefixLength", "()S", &[])
                    .and_then(|v| v.s())
                    .unwrap_or(24);
                let prefix_u8 = if (1..=32).contains(&prefix_len) {
                    prefix_len as u8
                } else {
                    24
                };
                let (computed_bcast, gw) = compute_v4_broadcast_and_gateway(v4, prefix_u8);
                let bcast_target = format!("{computed_bcast}:8080");
                let gw_target = format!("{gw}:8080");
                if !out.contains(&bcast_target) {
                    out.push(bcast_target);
                }
                if !out.contains(&gw_target) {
                    out.push(gw_target);
                }
            }
        }
        jni_clear_err(&mut env, "NetworkInterface");
        out
    }
}

fn acquire_android_sync_locks() {
    #[cfg(target_os = "android")]
    {
        android_bridge::AUDIO_MUTED_BY_FOCUS.store(false, Ordering::Release);
        android_bridge::AUDIO_DUCKED_BY_FOCUS.store(false, Ordering::Release);
        android_bridge::acquire_sync_locks();
    }
}

fn start_android_foreground_service() {
    #[cfg(target_os = "android")]
    android_bridge::start_foreground_service();
}

fn release_android_sync_locks() {
    #[cfg(target_os = "android")]
    android_bridge::release_sync_locks();
}

fn set_active_session(flag: Arc<AtomicBool>, app: AppHandle) {
    #[cfg(target_os = "android")]
    android_bridge::set_active_session(flag, app);
    #[cfg(not(target_os = "android"))]
    let _ = (flag, app);
}

fn clear_active_session_if_matches(flag: &Arc<AtomicBool>) {
    #[cfg(target_os = "android")]
    android_bridge::clear_active_session_if_matches(flag);
    #[cfg(not(target_os = "android"))]
    let _ = flag;
}

#[cfg(target_os = "android")]
struct OboeCallbackState {
    engine: PlayoutEngine,
    play_flag: Arc<AtomicBool>,
    stream_broken: Arc<AtomicBool>,
    callback_alive: Arc<AtomicU64>,
    clock_state: Arc<ClockState>,
    mono_clock: MonoClock,
    hw_filter: HwLatencyFilter,
    last_hw_us: Arc<AtomicU64>,
    hw_settled: Arc<AtomicBool>,
    stats: Arc<NodeStats>,
    callback_count: u64,
}

#[cfg(target_os = "android")]
impl OboeCallbackState {
    fn next_speaker_now_us(&mut self, stream: &mut dyn AudioOutputStreamSafe) -> Option<f64> {
        let rate = stream.get_sample_rate();
        if rate > 0 {
            self.engine.out_rate = rate as f64;
        }
        let measured_ms = stream.calculate_latency_millis().ok();
        let hw_latency_us = self.hw_filter.update(
            measured_ms,
            stream.get_buffer_size_in_frames(),
            rate,
        )?;
        if self.hw_filter.settled {
            self.last_hw_us
                .store(hw_latency_us.to_bits(), Ordering::Release);
            self.hw_settled.store(true, Ordering::Release);
        }
        Some(self.clock_state.master_now_us(&self.mono_clock) + hw_latency_us)
    }

    fn publish_stats(&mut self, stream: &dyn AudioOutputStreamSafe) {
        self.stats
            .underruns
            .store(self.engine.underruns, Ordering::Relaxed);
        self.stats
            .queue_headroom_us
            .store(self.engine.queue_headroom_us, Ordering::Relaxed);

        if self.callback_count % 500 == 0 {
            let xruns = stream.get_xrun_count().unwrap_or(-1);
            let master_now = self.clock_state.master_now_us(&self.mono_clock);
            let q_lead_ms = self
                .engine
                .queue
                .front()
                .map(|p| (p.target_play_time as f64 - master_now) / 1000.0)
                .unwrap_or(0.0);
            eprintln!(
                "OBOE SYNC: rate={}Hz hw={:.2}ms err={:.0}us adj={:.1}ppm q={} lead={:.1}ms under={} xruns={}",
                stream.get_sample_rate(),
                self.hw_filter.estimate_us / 1000.0,
                self.engine.last_err_us,
                self.engine.last_rate_adj * 1_000_000.0,
                self.engine.queue.len(),
                q_lead_ms,
                self.engine.underruns,
                xruns
            );
        }
    }
}

#[cfg(target_os = "android")]
struct OboeF32Callback(OboeCallbackState);

#[cfg(target_os = "android")]
impl AudioOutputCallback for OboeF32Callback {
    type FrameType = (f32, Stereo);

    fn on_error_before_close(
        &mut self,
        _audio_stream: &mut dyn AudioOutputStreamSafe,
        error: OboeError,
    ) {
        eprintln!("OBOE ERROR (f32 before close): {:?}", error);
        self.0.stream_broken.store(true, Ordering::Release);
    }

    fn on_error_after_close(
        &mut self,
        _audio_stream: &mut dyn AudioOutputStreamSafe,
        error: OboeError,
    ) {
        eprintln!("OBOE ERROR (f32 after close): {:?}", error);
        self.0.stream_broken.store(true, Ordering::Release);
    }

    fn on_audio_ready(
        &mut self,
        audio_stream: &mut dyn AudioOutputStreamSafe,
        audio_data: &mut [(f32, f32)],
    ) -> DataCallbackResult {
        self.0.callback_count += 1;
        self.0.callback_alive.fetch_add(1, Ordering::Relaxed);
        let focus_muted = android_bridge::AUDIO_MUTED_BY_FOCUS.load(Ordering::Acquire);
        let focus_ducked = android_bridge::AUDIO_DUCKED_BY_FOCUS.load(Ordering::Acquire);
        let connected = self.0.play_flag.load(Ordering::Acquire) && !focus_muted;

        let Some(speaker_master_now) = self.0.next_speaker_now_us(audio_stream) else {
            audio_data.fill((0.0, 0.0));
            self.0
                .stats
                .rms_bits
                .store(0.0_f32.to_bits(), Ordering::Relaxed);
            return DataCallbackResult::Continue;
        };

        let out_frames = audio_data.len();
        let duck_gain = if focus_ducked { 0.25_f32 } else { 1.0_f32 };
        let mut sum_sq = 0.0_f32;
        self.0
            .engine
            .render(out_frames, connected, speaker_master_now, |idx, l, r| {
                let dl = l * duck_gain;
                let dr = r * duck_gain;
                sum_sq += dl * dl + dr * dr;
                audio_data[idx] = (dl, dr);
            });
        let rms = (sum_sq / (out_frames.max(1) * 2) as f32)
            .sqrt()
            .clamp(0.0, 1.0);
        self.0.stats.rms_bits.store(rms.to_bits(), Ordering::Relaxed);

        self.0.publish_stats(audio_stream);
        DataCallbackResult::Continue
    }
}

#[cfg(target_os = "android")]
struct OboeI16Callback(OboeCallbackState);

#[cfg(target_os = "android")]
impl AudioOutputCallback for OboeI16Callback {
    type FrameType = (i16, Stereo);

    fn on_error_before_close(
        &mut self,
        _audio_stream: &mut dyn AudioOutputStreamSafe,
        error: OboeError,
    ) {
        eprintln!("OBOE ERROR (i16 before close): {:?}", error);
        self.0.stream_broken.store(true, Ordering::Release);
    }

    fn on_error_after_close(
        &mut self,
        _audio_stream: &mut dyn AudioOutputStreamSafe,
        error: OboeError,
    ) {
        eprintln!("OBOE ERROR (i16 after close): {:?}", error);
        self.0.stream_broken.store(true, Ordering::Release);
    }

    fn on_audio_ready(
        &mut self,
        audio_stream: &mut dyn AudioOutputStreamSafe,
        audio_data: &mut [(i16, i16)],
    ) -> DataCallbackResult {
        self.0.callback_count += 1;
        self.0.callback_alive.fetch_add(1, Ordering::Relaxed);
        let focus_muted = android_bridge::AUDIO_MUTED_BY_FOCUS.load(Ordering::Acquire);
        let focus_ducked = android_bridge::AUDIO_DUCKED_BY_FOCUS.load(Ordering::Acquire);
        let connected = self.0.play_flag.load(Ordering::Acquire) && !focus_muted;

        let Some(speaker_master_now) = self.0.next_speaker_now_us(audio_stream) else {
            audio_data.fill((0, 0));
            self.0
                .stats
                .rms_bits
                .store(0.0_f32.to_bits(), Ordering::Relaxed);
            return DataCallbackResult::Continue;
        };

        let out_frames = audio_data.len();
        let to_i16 = |s: f32| (s.clamp(-1.0, 1.0) * 32767.0) as i16;
        let duck_gain = if focus_ducked { 0.25_f32 } else { 1.0_f32 };
        let mut sum_sq = 0.0_f32;

        self.0
            .engine
            .render(out_frames, connected, speaker_master_now, |idx, l, r| {
                let dl = l * duck_gain;
                let dr = r * duck_gain;
                sum_sq += dl * dl + dr * dr;
                audio_data[idx] = (to_i16(dl), to_i16(dr));
            });
        let rms = (sum_sq / (out_frames.max(1) * 2) as f32)
            .sqrt()
            .clamp(0.0, 1.0);
        self.0.stats.rms_bits.store(rms.to_bits(), Ordering::Relaxed);

        self.0.publish_stats(audio_stream);
        DataCallbackResult::Continue
    }
}

#[cfg(target_os = "android")]
fn run_oboe_stream<F>(
    stream: &mut oboe::AudioStreamAsync<oboe::Output, F>,
    keepalive_flag: &AtomicBool,
    stream_broken: &AtomicBool,
    callback_alive: &AtomicU64,
    init_tx: &mut Option<tokio::sync::oneshot::Sender<bool>>,
    label: &str,
) -> bool
where
    F: AudioOutputCallback + Send,
{
    let burst = stream.get_frames_per_burst().max(64);
    let cap = stream.get_buffer_capacity_in_frames().max(burst * 4);
    let _ = stream.set_buffer_size_in_frames((burst * 6).min(cap));
    eprintln!(
        "OBOE INIT ({}): api={:?} rate={}Hz burst={} buf={} mode={:?} sharing={:?}",
        label,
        stream.get_audio_api(),
        stream.get_sample_rate(),
        burst,
        stream.get_buffer_size_in_frames(),
        stream.get_performance_mode(),
        stream.get_sharing_mode()
    );

    if stream.request_start().is_err() {
        eprintln!("OBOE INIT: request_start failed ({})", label);
        return false;
    }

    if let Some(tx) = init_tx.take() {
        let _ = tx.send(true);
    }

    let mut last_cb = callback_alive.load(Ordering::Relaxed);
    let mut stalled_ticks = 0u32;

    while keepalive_flag.load(Ordering::Acquire) {
        if stream_broken.load(Ordering::Acquire) {
            eprintln!("OBOE WATCHDOG ({}): error callback triggered; restarting stream.", label);
            break;
        }
        let st = stream.get_state();
        if !matches!(
            st,
            StreamState::Started | StreamState::Starting | StreamState::Open
        ) {
            eprintln!("OBOE WATCHDOG ({}): unexpected state {:?}; restarting stream.", label, st);
            break;
        }
        let cur_cb = callback_alive.load(Ordering::Relaxed);
        if cur_cb == last_cb {
            stalled_ticks += 1;
            if stalled_ticks >= 15 {
                eprintln!(
                    "OBOE WATCHDOG ({}): audio callback stalled for 1.5s; restarting stream.",
                    label
                );
                break;
            }
        } else {
            last_cb = cur_cb;
            stalled_ticks = 0;
        }
        std::thread::sleep(Duration::from_millis(100));
    }

    let _ = stream.request_stop();
    true
}

#[cfg(target_os = "android")]
fn spawn_audio_thread(
    play_flag: Arc<AtomicBool>,
    keepalive_flag: Arc<AtomicBool>,
    clock_state: Arc<ClockState>,
    mono_clock: MonoClock,
    pkt_rx: Receiver<DecodedAudioFrame>,
    stats: Arc<NodeStats>,
    init_tx: tokio::sync::oneshot::Sender<bool>,
) {
    std::thread::spawn(move || {
        let mut init_tx_opt = Some(init_tx);
        let mut consecutive_open_failures = 0u32;
        let last_hw_us = Arc::new(AtomicU64::new(12_000.0_f64.to_bits()));
        let hw_settled = Arc::new(AtomicBool::new(false));

        while keepalive_flag.load(Ordering::Acquire) {
            let stream_broken = Arc::new(AtomicBool::new(false));
            let callback_alive = Arc::new(AtomicU64::new(0));
            let make_state = |rx: Receiver<DecodedAudioFrame>,
                              broken: Arc<AtomicBool>,
                              alive: Arc<AtomicU64>| {
                let hw_filter = if hw_settled.load(Ordering::Acquire) {
                    HwLatencyFilter::from_settled_seed(f64::from_bits(
                        last_hw_us.load(Ordering::Acquire),
                    ))
                } else {
                    HwLatencyFilter::new(12_000.0)
                };
                OboeCallbackState {
                    engine: PlayoutEngine::new(rx, 48_000),
                    play_flag: play_flag.clone(),
                    stream_broken: broken,
                    callback_alive: alive,
                    clock_state: clock_state.clone(),
                    mono_clock,
                    hw_filter,
                    last_hw_us: last_hw_us.clone(),
                    hw_settled: hw_settled.clone(),
                    stats: stats.clone(),
                    callback_count: 0,
                }
            };

            let mut started_once = false;

            let builder_f32 = AudioStreamBuilder::default()
                .set_output()
                .set_performance_mode(PerformanceMode::LowLatency)
                .set_sharing_mode(SharingMode::Shared)
                .set_usage(Usage::Media)
                .set_content_type(ContentType::Music)
                .set_channel_conversion_allowed(true)
                .set_format_conversion_allowed(true)
                .set_sample_rate_conversion_quality(SampleRateConversionQuality::Fastest)
                .set_stereo()
                .set_f32()
                .set_callback(OboeF32Callback(make_state(
                    pkt_rx.clone(),
                    stream_broken.clone(),
                    callback_alive.clone(),
                )));

            if let Ok(mut stream) = builder_f32.open_stream() {
                if run_oboe_stream(
                    &mut stream,
                    &keepalive_flag,
                    &stream_broken,
                    &callback_alive,
                    &mut init_tx_opt,
                    "low-latency-f32",
                ) {
                    started_once = true;
                }
            } else {
                eprintln!("OBOE INIT: low-latency f32 failed; trying low-latency i16");
                let builder_i16 = AudioStreamBuilder::default()
                    .set_output()
                    .set_performance_mode(PerformanceMode::LowLatency)
                    .set_sharing_mode(SharingMode::Shared)
                    .set_usage(Usage::Media)
                    .set_content_type(ContentType::Music)
                    .set_channel_conversion_allowed(true)
                    .set_format_conversion_allowed(true)
                    .set_sample_rate_conversion_quality(SampleRateConversionQuality::Fastest)
                    .set_stereo()
                    .set_i16()
                    .set_callback(OboeI16Callback(make_state(
                        pkt_rx.clone(),
                        stream_broken.clone(),
                        callback_alive.clone(),
                    )));

                if let Ok(mut stream) = builder_i16.open_stream() {
                    if run_oboe_stream(
                        &mut stream,
                        &keepalive_flag,
                        &stream_broken,
                        &callback_alive,
                        &mut init_tx_opt,
                        "low-latency-i16",
                    ) {
                        started_once = true;
                    }
                } else {
                    eprintln!("OBOE INIT: low-latency i16 failed; trying standard i16 fallback");
                    let builder_compat = AudioStreamBuilder::default()
                        .set_output()
                        .set_performance_mode(PerformanceMode::None)
                        .set_sharing_mode(SharingMode::Shared)
                        .set_usage(Usage::Media)
                        .set_content_type(ContentType::Music)
                        .set_channel_conversion_allowed(true)
                        .set_format_conversion_allowed(true)
                        .set_stereo()
                        .set_i16()
                        .set_callback(OboeI16Callback(make_state(
                            pkt_rx.clone(),
                            stream_broken.clone(),
                            callback_alive.clone(),
                        )));

                    match builder_compat.open_stream() {
                        Ok(mut stream) => {
                            if run_oboe_stream(
                                &mut stream,
                                &keepalive_flag,
                                &stream_broken,
                                &callback_alive,
                                &mut init_tx_opt,
                                "compat-i16",
                            ) {
                                started_once = true;
                            }
                        }
                        Err(e) => {
                            eprintln!("OBOE INIT: all open_stream attempts failed: {:?}", e);
                        }
                    }
                }
            }

            if !keepalive_flag.load(Ordering::Acquire) {
                break;
            }

            if started_once {
                consecutive_open_failures = 0;
                std::thread::sleep(Duration::from_millis(120));
            } else {
                consecutive_open_failures += 1;
                if consecutive_open_failures >= 5 {
                    if let Some(tx) = init_tx_opt.take() {
                        let _ = tx.send(false);
                        break;
                    }
                }
                std::thread::sleep(Duration::from_millis(250));
            }
        }
    });
}

#[cfg(not(target_os = "android"))]
#[inline]
fn write_output_frame_f32(data: &mut [f32], out_ch: usize, frame_idx: usize, l: f32, r: f32) {
    let base = frame_idx * out_ch;
    match out_ch {
        1 => data[base] = (l + r) * 0.5,
        2 => {
            data[base] = l;
            data[base + 1] = r;
        }
        _ => {
            data[base] = l;
            data[base + 1] = r;
            for ch in 2..out_ch {
                data[base + ch] = 0.0;
            }
        }
    }
}

#[cfg(not(target_os = "android"))]
#[inline]
fn write_output_frame_i16(data: &mut [i16], out_ch: usize, frame_idx: usize, l: f32, r: f32) {
    let to_i16 = |s: f32| (s.clamp(-1.0, 1.0) * 32767.0) as i16;
    let base = frame_idx * out_ch;
    match out_ch {
        1 => data[base] = to_i16((l + r) * 0.5),
        2 => {
            data[base] = to_i16(l);
            data[base + 1] = to_i16(r);
        }
        _ => {
            data[base] = to_i16(l);
            data[base + 1] = to_i16(r);
            for ch in 2..out_ch {
                data[base + ch] = 0;
            }
        }
    }
}

#[cfg(not(target_os = "android"))]
fn spawn_audio_thread(
    play_flag: Arc<AtomicBool>,
    keepalive_flag: Arc<AtomicBool>,
    clock_state: Arc<ClockState>,
    mono_clock: MonoClock,
    pkt_rx: Receiver<DecodedAudioFrame>,
    stats: Arc<NodeStats>,
    init_tx: tokio::sync::oneshot::Sender<bool>,
) {
    std::thread::spawn(move || {
        let host = cpal::default_host();
        let Some(device) = host.default_output_device() else {
            let _ = init_tx.send(false);
            return;
        };
        let Ok(supported_config) = device.default_output_config() else {
            let _ = init_tx.send(false);
            return;
        };

        let sample_format = supported_config.sample_format();
        let stream_config: cpal::StreamConfig = supported_config.into();
        let out_ch = stream_config.channels.max(1) as usize;
        let out_rate = stream_config.sample_rate.0;
        let mut engine = PlayoutEngine::new(pkt_rx, out_rate);

        let stream_result = match sample_format {
            SampleFormat::F32 => device.build_output_stream(
                &stream_config,
                move |data: &mut [f32], _| {
                    let connected = play_flag.load(Ordering::Acquire);
                    let master_now = clock_state.master_now_us(&mono_clock);
                    let frames = data.len() / out_ch;
                    let mut sum_sq = 0.0_f32;
                    engine.render(frames, connected, master_now, |idx, l, r| {
                        sum_sq += l * l + r * r;
                        write_output_frame_f32(data, out_ch, idx, l, r);
                    });
                    let rms = (sum_sq / (frames.max(1) * 2) as f32).sqrt().clamp(0.0, 1.0);
                    stats.rms_bits.store(rms.to_bits(), Ordering::Relaxed);
                    stats.underruns.store(engine.underruns, Ordering::Relaxed);
                    stats
                        .queue_headroom_us
                        .store(engine.queue_headroom_us, Ordering::Relaxed);
                },
                |err| eprintln!("AUDIO RUNTIME ERROR (f32): {err}"),
                None,
            ),
            SampleFormat::I16 => device.build_output_stream(
                &stream_config,
                move |data: &mut [i16], _| {
                    let connected = play_flag.load(Ordering::Acquire);
                    let master_now = clock_state.master_now_us(&mono_clock);
                    let frames = data.len() / out_ch;
                    let mut sum_sq = 0.0_f32;
                    engine.render(frames, connected, master_now, |idx, l, r| {
                        sum_sq += l * l + r * r;
                        write_output_frame_i16(data, out_ch, idx, l, r);
                    });
                    let rms = (sum_sq / (frames.max(1) * 2) as f32).sqrt().clamp(0.0, 1.0);
                    stats.rms_bits.store(rms.to_bits(), Ordering::Relaxed);
                    stats.underruns.store(engine.underruns, Ordering::Relaxed);
                    stats
                        .queue_headroom_us
                        .store(engine.queue_headroom_us, Ordering::Relaxed);
                },
                |err| eprintln!("AUDIO RUNTIME ERROR (i16): {err}"),
                None,
            ),
            _ => {
                let _ = init_tx.send(false);
                return;
            }
        };

        let Ok(stream) = stream_result else {
            let _ = init_tx.send(false);
            return;
        };
        if stream.play().is_err() {
            let _ = init_tx.send(false);
            return;
        }
        let _ = init_tx.send(true);
        while keepalive_flag.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(100));
        }
    });
}

fn fallback_subnet_broadcasts() -> Vec<String> {
    let mut out = Vec::new();
    let probes = [
        "8.8.8.8:80",
        "192.168.137.1:80",
        "192.168.43.1:80",
        "172.20.10.1:80",
        "192.168.1.1:80",
        "192.168.0.1:80",
        "10.0.0.1:80",
        "172.16.0.1:80",
    ];
    for probe in probes {
        let Ok(sock) = std::net::UdpSocket::bind("0.0.0.0:0") else {
            continue;
        };
        if sock.connect(probe).is_err() {
            continue;
        }
        if let Ok(local) = sock.local_addr() {
            if let std::net::IpAddr::V4(ip) = local.ip() {
                let [a, b, c, _] = ip.octets();
                if ip.is_loopback() || ip.is_unspecified() || (a == 169 && b == 254) {
                    continue;
                }
                for target in [format!("{a}.{b}.{c}.255:8080"), format!("{a}.{b}.{c}.1:8080")] {
                    if !out.contains(&target) {
                        out.push(target);
                    }
                }
            }
        }
    }
    out
}

fn build_discovery_targets() -> Vec<String> {
    let mut targets = vec!["255.255.255.255:8080".to_string()];
    #[cfg(target_os = "android")]
    {
        for t in android_bridge::get_lan_broadcast_targets() {
            if !targets.contains(&t) {
                targets.push(t);
            }
        }
    }
    if targets.len() == 1 {
        for sub in fallback_subnet_broadcasts() {
            if !targets.contains(&sub) {
                targets.push(sub);
            }
        }
    }
    eprintln!("SYNC DISCOVERY TARGETS: {:?}", targets);
    targets
}

fn drain_tokio_udp_socket(sock: &UdpSocket) {
    let mut drain_buf = [0u8; 1024];
    for _ in 0..64 {
        if sock.try_recv_from(&mut drain_buf).is_err() {
            break;
        }
    }
}

fn parse_matching_pong(buf: &[u8], expected_t1: u64) -> Option<SyncPong> {
    let pong = bincode::deserialize::<SyncPong>(buf).ok()?;
    if pong.client_send_time == expected_t1 {
        Some(pong)
    } else {
        None
    }
}

async fn recv_matching_pong(
    sock: &UdpSocket,
    expected_t1: u64,
    mono_clock: &MonoClock,
    max_wait: Duration,
) -> Option<(SocketAddr, SyncPong, f64)> {
    let deadline = tokio::time::Instant::now() + max_wait;
    let mut buf = [0u8; 1024];
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return None;
        }
        match timeout(remaining, sock.recv_from(&mut buf)).await {
            Ok(Ok((len, src))) => {
                let t4 = mono_clock.local_now_us();
                if let Some(pong) = parse_matching_pong(&buf[..len], expected_t1) {
                    return Some((src, pong, t4));
                }
            }
            Ok(Err(_)) | Err(_) => return None,
        }
    }
}

struct TelemetryDeduper {
    last_key: Option<(String, u32, u32, i32, i64, u32)>,
    last_emit: Instant,
}

impl TelemetryDeduper {
    fn new() -> Self {
        Self {
            last_key: None,
            last_emit: Instant::now() - Duration::from_secs(10),
        }
    }

    fn emit_if_needed(&mut self, app: &AppHandle, tel: SyncTelemetry, force: bool) {
        let key = (
            tel.status.clone(),
            tel.drops_recovered,
            tel.buffer_ms.round() as u32,
            (tel.latency * 10.0).round() as i32,
            (tel.theta / 10.0).round() as i64,
            (tel.rms * 100.0).round() as u32,
        );
        let changed = self.last_key.as_ref() != Some(&key);
        if force || changed || self.last_emit.elapsed() >= Duration::from_secs(2) {
            self.last_key = Some(key);
            self.last_emit = Instant::now();
            let _ = app.emit("sync-update", tel);
        }
    }
}

#[command]
async fn connect_to_hub(app_handle: AppHandle, state: State<'_, AppState>) -> Result<String, String> {
    let session_flag = {
        let mut ctrl = state.session.lock().unwrap();
        if ctrl.is_connected {
            return Ok("Already connected.".to_string());
        }
        if ctrl.is_connecting {
            return Err("Connection already in progress.".to_string());
        }
        ctrl.is_connecting = true;
        let flag = Arc::new(AtomicBool::new(true));
        if let Some(old) = ctrl.active_cancel.replace(flag.clone()) {
            old.store(false, Ordering::Release);
        }
        flag
    };

    let mut guard = ConnectGuard {
        session_flag: session_flag.clone(),
        app_handle: app_handle.clone(),
        defused: false,
    };

    set_active_session(session_flag.clone(), app_handle.clone());
    acquire_android_sync_locks();
    let mono_clock = MonoClock::new();
    let mut seed = mono_clock.wall_epoch_us()
        ^ (std::process::id() as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ (&guard as *const _ as u64);
    seed ^= seed >> 30;
    seed = seed.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    seed ^= seed >> 27;
    seed = seed.wrapping_mul(0x94D0_49BB_1331_11EB);
    let client_id = (seed ^ (seed >> 31)).max(1);

    let stats = Arc::new(NodeStats {
        client_id,
        underruns: AtomicU32::new(0),
        drops_recovered: AtomicU32::new(0),
        drops_unrecovered: AtomicU32::new(0),
        queue_headroom_us: AtomicI32::new(0),
        playout_buffer_us: AtomicU32::new(100_000),
        rms_bits: AtomicU32::new(0.0_f32.to_bits()),
    });

    // 1. ZERO-CONFIG MULTI-INTERFACE DISCOVERY + UNICAST CALIBRATION
    let sync_socket = UdpSocket::bind("0.0.0.0:0")
        .await
        .map_err(|e| e.to_string())?;
    sync_socket
        .set_broadcast(true)
        .map_err(|e| e.to_string())?;
    tune_tokio_udp_socket(&sync_socket, Some(262_144), Some(262_144), Some(DSCP_EF_TOS));

    let discovery_targets = build_discovery_targets();
    let mut initial_samples: Vec<(f64, f64, f64)> = Vec::with_capacity(45);
    let mut server_ip = String::new();
    let mut unicast_target = String::new();
    let mut initial_buf_ms = 100.0;

    let _ = app_handle.emit(
        "sync-update",
        SyncTelemetry {
            status: "Auto-Discovering Hub...".to_string(),
            alpha: 1.0,
            theta: 0.0,
            latency: 0.0,
            buffer_ms: initial_buf_ms,
            drops_recovered: 0,
            rms: 0.0,
        },
    );

    for i in 0..45 {
        if !session_flag.load(Ordering::Acquire) {
            return Err("Connection cancelled.".to_string());
        }

        drain_tokio_udp_socket(&sync_socket);

        let t1 = mono_clock.local_now_us();
        let expected_t1 = t1.round() as u64;
        let ping = SyncPing {
            client_send_time: expected_t1,
            client_id,
            underruns: 0,
            drops_recovered: 0,
            drops_unrecovered: 0,
            queue_headroom_us: 0,
        };
        let bytes = bincode::serialize(&ping).unwrap();

        if unicast_target.is_empty() {
            for dest in &discovery_targets {
                let _ = sync_socket.send_to(&bytes, dest).await;
            }
        } else {
            let _ = sync_socket.send_to(&bytes, &unicast_target).await;
        }

        if let Some((src, pong, t4)) =
            recv_matching_pong(&sync_socket, expected_t1, &mono_clock, Duration::from_millis(200))
                .await
        {
            let was_discovery = unicast_target.is_empty();
            if was_discovery {
                // Latch server_ip / unicast_target ONLY AFTER SyncPong deserializes & matches t1
                server_ip = src.ip().to_string();
                unicast_target = format!("{}:8080", server_ip);
            }

            initial_buf_ms = pong.playout_buffer_us as f64 / 1000.0;
            stats
                .playout_buffer_us
                .store(pong.playout_buffer_us, Ordering::Relaxed);

            if !was_discovery {
                let t2 = pong.master_recv_time as f64;
                let t3 = pong.master_send_time as f64;
                let rtt = ((t4 - t1) - (t3 - t2)).max(0.0);
                let offset = ((t2 - t1) + (t3 - t4)) / 2.0;
                initial_samples.push((rtt, t1, offset));
            }
        } else if unicast_target.is_empty() && i >= 18 {
            break;
        }

        tokio::time::sleep(Duration::from_millis(12)).await;

        if i % 10 == 0 && !unicast_target.is_empty() {
            let _ = app_handle.emit(
                "sync-update",
                SyncTelemetry {
                    status: format!("Calibrating Unicast Sync ({}/45)...", i),
                    alpha: 1.0,
                    theta: 0.0,
                    latency: 0.0,
                    buffer_ms: initial_buf_ms,
                    drops_recovered: 0,
                    rms: 0.0,
                },
            );
        }
    }

    if initial_samples.len() < 8 {
        return Err("Hub not found on Wi-Fi / Hotspot. Start Hub Broadcast on same network.".to_string());
    }

    initial_samples.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
    let keep = ((initial_samples.len() as f64 * 0.35).ceil() as usize).max(4);
    let best_samples: Vec<(f64, f64, f64)> = initial_samples.into_iter().take(keep).collect();

    let (_, init_theta, _) = weighted_ols(&best_samples, false);
    let init_latency_ms = best_samples.iter().map(|s| (s.0 / 2.0) / 1000.0).sum::<f64>()
        / best_samples.len() as f64;

    eprintln!(
        "SYNC INIT: server={} best_n={} min_rtt={:.2}ms max_best_rtt={:.2}ms init_theta={:.0}us",
        server_ip,
        best_samples.len(),
        best_samples.first().map(|s| s.0 / 1000.0).unwrap_or(0.0),
        best_samples.last().map(|s| s.0 / 1000.0).unwrap_or(0.0),
        init_theta
    );

    let t0 = mono_clock.wall_epoch_us() as f64;
    let clock_state = Arc::new(ClockState::new(t0, 1.0, init_theta));

    let _ = app_handle.emit(
        "sync-update",
        SyncTelemetry {
            status: format!("LOCKED TO HUB: {}", server_ip),
            alpha: 1.0,
            theta: init_theta,
            latency: init_latency_ms,
            buffer_ms: initial_buf_ms,
            drops_recovered: 0,
            rms: 0.0,
        },
    );

    let (pkt_tx, pkt_rx) = bounded::<DecodedAudioFrame>(256);
    let (init_tx, init_rx) = tokio::sync::oneshot::channel::<bool>();

    spawn_audio_thread(
        session_flag.clone(),
        session_flag.clone(),
        clock_state.clone(),
        mono_clock,
        pkt_rx,
        stats.clone(),
        init_tx,
    );

    let init_success = matches!(
        timeout(Duration::from_secs(5), init_rx).await,
        Ok(Ok(true))
    );

    if !init_success {
        return Err("Failed to initialize audio output device.".to_string());
    }

    // Bind UDP :8081 BEFORE promoting connection or starting ForegroundService so bind errors surface to UI.
    let mut bound_audio_socket = None;
    let mut last_bind_err = String::new();
    for attempt in 0..20 {
        if !session_flag.load(Ordering::Acquire) {
            return Err("Connection cancelled.".to_string());
        }
        match bind_reuse_udp_socket("0.0.0.0:8081") {
            Ok(s) => {
                bound_audio_socket = Some(s);
                break;
            }
            Err(e) => {
                last_bind_err = e.to_string();
                if attempt < 19 {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        }
    }
    let mut audio_socket = match bound_audio_socket {
        Some(s) => s,
        None => {
            return Err(format!("Failed to bind UDP port 8081: {last_bind_err}"));
        }
    };

    if !session_flag.load(Ordering::Acquire) {
        return Err("Connection cancelled.".to_string());
    }
    {
        let mut ctrl = state.session.lock().unwrap();
        if !ctrl
            .active_cancel
            .as_ref()
            .is_some_and(|f| Arc::ptr_eq(f, &session_flag))
        {
            return Err("Connection cancelled.".to_string());
        }
        ctrl.is_connecting = false;
        ctrl.is_connected = true;
    }

    // Start Android ForegroundService ONLY AFTER discovery + audio init + :8081 bind succeed!
    start_android_foreground_service();
    let _ = app_handle.emit("connection-state", true);

    // THREAD 2: Large-SO_RCVBUF UDP Audio Listener + FEC Reconstructor
    let listen_flag = session_flag.clone();
    let recv_stats = stats.clone();
    let app_handle_recv = app_handle.clone();
    std::thread::spawn(move || {
        tune_std_udp_socket(&audio_socket, Some(1_048_576), None, Some(DSCP_EF_TOS));
        let _ = audio_socket.set_read_timeout(Some(Duration::from_millis(50)));

        let mut fec = FecReceiver::new();
        let mut decoded_batch = Vec::with_capacity(4);
        let mut buf = [0u8; 8192];
        let mut net_errs = 0u32;

        while listen_flag.load(Ordering::Acquire) {
            match audio_socket.recv_from(&mut buf) {
                Ok((len, _)) => {
                    net_errs = 0;
                    if let Ok(packet) = bincode::deserialize::<AudioPacket>(&buf[..len]) {
                        fec.ingest(&packet, &mut decoded_batch);
                        recv_stats
                            .drops_recovered
                            .store(fec.drops_recovered, Ordering::Relaxed);
                        recv_stats
                            .drops_unrecovered
                            .store(fec.drops_unrecovered, Ordering::Relaxed);
                        for frame in decoded_batch.drain(..) {
                            let _ = pkt_tx.try_send(frame);
                        }
                    }
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock
                            | std::io::ErrorKind::TimedOut
                            | std::io::ErrorKind::Interrupted
                    ) =>
                {
                    net_errs = 0;
                }
                Err(err) => {
                    net_errs = net_errs.saturating_add(1);
                    if net_errs >= 10 {
                        match bind_reuse_udp_socket("0.0.0.0:8081") {
                            Ok(fresh) => {
                                tune_std_udp_socket(&fresh, Some(1_048_576), None, Some(DSCP_EF_TOS));
                                let _ = fresh.set_read_timeout(Some(Duration::from_millis(50)));
                                audio_socket = fresh;
                                net_errs = 0;
                            }
                            Err(bind_err) => {
                                eprintln!(
                                    "AUDIO NET: rebind :8081 failed after recv err ({err}): {bind_err}"
                                );
                                let _ = app_handle_recv.emit(
                                    "sync-update",
                                    SyncTelemetry {
                                        status: format!("Socket :8081 error: {bind_err}"),
                                        alpha: 1.0,
                                        theta: 0.0,
                                        latency: 0.0,
                                        buffer_ms: recv_stats
                                            .playout_buffer_us
                                            .load(Ordering::Relaxed)
                                            as f64
                                            / 1000.0,
                                        drops_recovered: recv_stats
                                            .drops_recovered
                                            .load(Ordering::Relaxed),
                                        rms: 0.0,
                                    },
                                );
                                std::thread::sleep(Duration::from_millis(100));
                            }
                        }
                    }
                }
            }
        }
    });

    // BACKGROUND SYNC TASK: Closed-loop telemetry + RTT²-Weighted Centered OLS + Auto-Recovery
    let sync_flag = session_flag.clone();
    let app_handle_bg = app_handle.clone();
    let mut hub_addr = unicast_target;

    tokio::spawn(async move {
        let mut ka_socket = match UdpSocket::bind("0.0.0.0:0").await {
            Ok(s) => s,
            Err(e) => {
                eprintln!("SYNC TASK: bind failed: {e}");
                return;
            }
        };
        let _ = ka_socket.set_broadcast(true);
        tune_tokio_udp_socket(&ka_socket, Some(262_144), Some(262_144), Some(DSCP_EF_TOS));

        let mut history: VecDeque<(f64, f64, f64)> = best_samples
            .iter()
            .map(|&(rtt, t1, offset)| (rtt, t1 - t0, offset))
            .collect();
        let mut min_rtt_us = best_samples.iter().map(|s| s.0).fold(f64::MAX, f64::min);
        let mut smoothed_theta = init_theta;
        let mut diag_counter = 0u32;
        let mut missed_pongs = 0u32;
        let mut epoch_jump_streak = 0u32;
        let mut burst_remaining = 0u32;
        let mut deduper = TelemetryDeduper::new();

        while sync_flag.load(Ordering::Acquire) {
            drain_tokio_udp_socket(&ka_socket);

            let t1 = mono_clock.local_now_us();
            let expected_t1 = t1.round() as u64;
            let ping = SyncPing {
                client_send_time: expected_t1,
                client_id: stats.client_id,
                underruns: stats.underruns.load(Ordering::Relaxed),
                drops_recovered: stats.drops_recovered.load(Ordering::Relaxed),
                drops_unrecovered: stats.drops_unrecovered.load(Ordering::Relaxed),
                queue_headroom_us: stats.queue_headroom_us.load(Ordering::Relaxed),
            };

            if let Ok(bytes) = bincode::serialize(&ping) {
                let send_ok = ka_socket.send_to(&bytes, &hub_addr).await.is_ok();
                if !send_ok || missed_pongs >= 8 {
                    // Recover cleanly from Wi-Fi roam, sleep wake, or Hub restart on new IP
                    if let Ok(fresh) = UdpSocket::bind("0.0.0.0:0").await {
                        let _ = fresh.set_broadcast(true);
                        tune_tokio_udp_socket(&fresh, Some(262_144), Some(262_144), Some(DSCP_EF_TOS));
                        ka_socket = fresh;
                    }
                    for dest in build_discovery_targets() {
                        let _ = ka_socket.send_to(&bytes, &dest).await;
                    }
                    let _ = ka_socket.send_to(&bytes, &hub_addr).await;
                }
            }

            if let Some((src, pong, t4)) =
                recv_matching_pong(&ka_socket, expected_t1, &mono_clock, Duration::from_millis(300))
                    .await
            {
                missed_pongs = 0;
                let fresh_hub = format!("{}:8080", src.ip());
                let hub_migrated = fresh_hub != hub_addr;
                if hub_migrated {
                    eprintln!("SYNC RECOVERY: Hub migrated {} -> {}", hub_addr, fresh_hub);
                    hub_addr = fresh_hub;
                }

                stats
                    .playout_buffer_us
                    .store(pong.playout_buffer_us, Ordering::Relaxed);

                let t2 = pong.master_recv_time as f64;
                let t3 = pong.master_send_time as f64;
                let rtt = ((t4 - t1) - (t3 - t2)).max(0.0);

                if rtt < min_rtt_us {
                    min_rtt_us = rtt;
                } else {
                    min_rtt_us += ((rtt - min_rtt_us) * 0.02).clamp(35.0, 500.0);
                }

                let rtt_limit = (min_rtt_us * 1.45 + 3_000.0).max(15_000.0);
                if rtt <= rtt_limit {
                    let offset = ((t2 - t1) + (t3 - t4)) / 2.0;
                    let latency_ms = (rtt / 2.0) / 1000.0;

                    let jump_us = (offset - smoothed_theta).abs();
                    if jump_us > 15_000.0 {
                        epoch_jump_streak = epoch_jump_streak.saturating_add(1);
                        if hub_migrated || rtt < 25_000.0 || epoch_jump_streak >= 2 {
                            eprintln!(
                                "SYNC EPOCH RESET: jump={:.2}ms rtt={:.2}ms -> re-centering clock",
                                jump_us / 1000.0,
                                rtt / 1000.0
                            );
                            history.clear();
                            smoothed_theta = offset;
                            min_rtt_us = rtt;
                            epoch_jump_streak = 0;
                            burst_remaining = 8;
                            clock_state.set(t1, 1.0, offset);
                        }
                    } else {
                        epoch_jump_streak = 0;
                    }

                    if history.len() >= 80 {
                        history.pop_front();
                    }
                    history.push_back((rtt, t1 - t0, offset));

                    if history.len() >= 10 {
                        let mut sorted: Vec<(f64, f64, f64)> = history.iter().copied().collect();
                        sorted.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap());
                        let clean_len = ((sorted.len() * 2) / 5).max(6).min(sorted.len());
                        let clean = &sorted[..clean_len];

                        let mut x_min = f64::MAX;
                        let mut x_max = f64::MIN;
                        for &(_, x, _) in clean {
                            x_min = x_min.min(x);
                            x_max = x_max.max(x);
                        }
                        let x_span = x_max - x_min;
                        let allow_slope = clean.len() >= 18 && x_span >= 25_000_000.0;

                        let (w_mean_x, w_mean_y, m) = weighted_ols(clean, allow_slope);
                        let new_alpha = 1.0 + m;
                        if history.len() == 10 && burst_remaining > 0 {
                            smoothed_theta = w_mean_y;
                        } else {
                            smoothed_theta += (w_mean_y - smoothed_theta) * 0.35;
                        }
                        let t_ref = t0 + w_mean_x;

                        clock_state.set(t_ref, new_alpha, smoothed_theta);

                        diag_counter += 1;
                        if diag_counter % 8 == 0 {
                            eprintln!(
                                "SYNC DIAG: rtt={:.2}ms min={:.2}ms dtheta={:.0}us alpha={:.7} buf={:.0}ms",
                                rtt / 1000.0,
                                min_rtt_us / 1000.0,
                                w_mean_y - init_theta,
                                new_alpha,
                                pong.playout_buffer_us as f64 / 1000.0
                            );
                        }

                        deduper.emit_if_needed(
                            &app_handle_bg,
                            SyncTelemetry {
                                status: "ACTIVE SYNC".to_string(),
                                alpha: new_alpha,
                                theta: smoothed_theta,
                                latency: latency_ms,
                                buffer_ms: pong.playout_buffer_us as f64 / 1000.0,
                                drops_recovered: stats.drops_recovered.load(Ordering::Relaxed),
                                rms: f32::from_bits(stats.rms_bits.load(Ordering::Relaxed)),
                            },
                            false,
                        );
                    }
                }
            } else {
                missed_pongs = missed_pongs.saturating_add(1);
                if missed_pongs >= 10 {
                    deduper.emit_if_needed(
                        &app_handle_bg,
                        SyncTelemetry {
                            status: "Re-acquiring Hub...".to_string(),
                            alpha: 1.0,
                            theta: smoothed_theta,
                            latency: 0.0,
                            buffer_ms: stats.playout_buffer_us.load(Ordering::Relaxed) as f64
                                / 1000.0,
                            drops_recovered: stats.drops_recovered.load(Ordering::Relaxed),
                            rms: f32::from_bits(stats.rms_bits.load(Ordering::Relaxed)),
                        },
                        false,
                    );
                }
            }

            let sleep_ms = if burst_remaining > 0 {
                burst_remaining -= 1;
                15
            } else {
                350
            };
            tokio::time::sleep(Duration::from_millis(sleep_ms)).await;
        }
    });

    guard.defused = true;
    Ok("Connected and Synced.".to_string())
}

#[command]
fn disconnect(app_handle: AppHandle, state: State<AppState>) -> String {
    let active = {
        let mut ctrl = state.session.lock().unwrap();
        ctrl.is_connecting = false;
        ctrl.is_connected = false;
        ctrl.active_cancel.take()
    };
    if let Some(flag) = active {
        flag.store(false, Ordering::Release);
        clear_active_session_if_matches(&flag);
    }
    release_android_sync_locks();
    let _ = app_handle.emit("connection-state", false);
    "Disconnected.".to_string()
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .manage(AppState {
            session: Mutex::new(SessionControl {
                active_cancel: None,
                is_connecting: false,
                is_connected: false,
            }),
        })
        .invoke_handler(tauri::generate_handler![connect_to_hub, disconnect])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hw_latency_filter_rejects_dma_sawtooth_at_startup_and_locks_center() {
        let mut filter = HwLatencyFilter::new(12_000.0);
        let true_center_ms = 13.35;
        let sawtooth = [
            12.40, 14.30, 12.45, 14.25, 12.50, 14.20, 12.55, 14.15, 12.40, 14.32, 12.48, 14.22,
            12.42, 14.28, 12.52, 14.18,
        ];

        for (idx, &sample_ms) in sawtooth.iter().enumerate() {
            let res = filter.update(Some(sample_ms), 192, 48_000);
            if idx < 15 {
                assert!(res.is_none());
            } else {
                let est_ms = res.unwrap() / 1000.0;
                assert!((est_ms - true_center_ms).abs() < 0.08);
            }
        }
    }

    #[test]
    fn hw_latency_filter_falls_back_cleanly_for_opensl_legacy_devices() {
        let mut filter = HwLatencyFilter::new(12_000.0);
        for _ in 0..35 {
            assert!(filter.update(None, 512, 44_100).is_none());
        }
        let fallback_us = filter.update(None, 512, 44_100).unwrap();
        assert!((12_000.0..=200_000.0).contains(&fallback_us));
    }

    #[test]
    fn hw_latency_filter_preserves_settled_seed_and_adapts_on_route_change() {
        let mut filter = HwLatencyFilter::from_settled_seed(13_500.0);
        // Immediate output without 16-callback mute
        let first = filter.update(Some(13.6), 192, 48_000).unwrap();
        assert!((first - 13_500.0).abs() < 200.0);

        // Route change to 180 ms Bluetooth A2DP converges quickly after 6 divergent callbacks
        let mut latest = first;
        for _ in 0..16 {
            latest = filter.update(Some(180.0), 192, 48_000).unwrap();
        }
        assert!(latest > 140_000.0, "Expected fast route adaptation; got {latest}");
    }

    #[test]
    fn pong_verification_rejects_stale_and_malformed_packets() {
        assert!(parse_matching_pong(&[1, 2, 3], 42).is_none());

        let stale = SyncPong {
            client_send_time: 100,
            master_recv_time: 200,
            master_send_time: 201,
            playout_buffer_us: 100_000,
            trim_us: 0,
        };
        let stale_bytes = bincode::serialize(&stale).unwrap();
        assert!(parse_matching_pong(&stale_bytes, 101).is_none());
        assert!(parse_matching_pong(&stale_bytes, 100).is_some());
    }

    #[test]
    fn subnet_broadcast_handles_non_24_prefixes() {
        assert_eq!(
            compute_v4_broadcast_and_gateway(Ipv4Addr::new(172, 16, 4, 20), 16),
            (Ipv4Addr::new(172, 16, 255, 255), Ipv4Addr::new(172, 16, 0, 1))
        );
        assert_eq!(
            compute_v4_broadcast_and_gateway(Ipv4Addr::new(10, 20, 3, 45), 22),
            (Ipv4Addr::new(10, 20, 3, 255), Ipv4Addr::new(10, 20, 0, 1))
        );
        assert_eq!(
            compute_v4_broadcast_and_gateway(Ipv4Addr::new(192, 168, 3, 45), 23),
            (Ipv4Addr::new(192, 168, 3, 255), Ipv4Addr::new(192, 168, 2, 1))
        );
        assert_eq!(
            compute_v4_broadcast_and_gateway(Ipv4Addr::new(192, 168, 1, 140), 25),
            (Ipv4Addr::new(192, 168, 1, 255), Ipv4Addr::new(192, 168, 1, 129))
        );
    }

    #[test]
    fn weighted_ols_prioritizes_low_rtt_samples_over_jittered_samples() {
        // 3 ultra-clean 2 ms pings report true offset = 10_000 us;
        // 3 noisy 25 ms queued pings bias offset to 22_000 us.
        let clean = vec![
            (2_000.0, 0.0, 10_000.0),
            (2_200.0, 1_000_000.0, 10_050.0),
            (2_100.0, 2_000_000.0, 9_950.0),
            (25_000.0, 3_000_000.0, 22_000.0),
            (26_000.0, 4_000_000.0, 23_000.0),
            (27_000.0, 5_000_000.0, 24_000.0),
        ];
        let (_, w_mean_y, _) = weighted_ols(&clean, false);
        assert!(
            (w_mean_y - 10_000.0).abs() < 600.0,
            "Low-RTT pings should dominate; got w_mean_y={w_mean_y}"
        );
    }
}
