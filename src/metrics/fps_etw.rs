//! Capture FPS / frametime par ETW (Event Tracing for Windows), même principe
//! que PresentMon / CapFrameX / RTSS "PresentMon mode" :
//!
//! - session temps réel abonnée aux fournisseurs `Microsoft-Windows-DXGI`
//!   (D3D10/11/12, et Vulkan/OpenGL quand le pilote présente via DXGI) et
//!   `Microsoft-Windows-D3D9` ;
//! - `Present_Start` et `Present_Stop` sont appariés par thread (voir
//!   `present.rs`) : une image n'est comptée que si le Present a réussi et
//!   n'est pas imbriqué dans un autre ; on pousse alors (pid, swapchain,
//!   horodatage QPC du Start) dans un ring SPSC
//!   pré-alloué ; l'UI choisit le processus qui dessine (jeu, ou enfant d'un
//!   launcher) ;
//! - aucune injection dans le jeu, aucun hook : compatible anti-cheat.
//!
//! Droits : administrateur OU membre du groupe « Utilisateurs du journal de
//! performances » (S-1-5-32-559). Sinon `StartTrace` renvoie ACCESS_DENIED et
//! l'overlay affiche "FPS N/A".

use crate::present::{Counts, PresentTracker};
use crate::shared::{FpsStatus, FrameSample, Shared};
use crate::util::wide;
use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_SUCCESS, WIN32_ERROR};
use windows::Win32::System::Diagnostics::Etw::*;
use windows::core::{GUID, PCWSTR, PWSTR};

const SESSION_NAME: &str = "PerfOverlay-FrameCapture";

/// Microsoft-Windows-DXGI
const DXGI_PROVIDER: GUID = GUID::from_u128(0xCA11C036_0102_4A2D_A6AD_F03CFED5D3C9);
/// Microsoft-Windows-D3D9
const D3D9_PROVIDER: GUID = GUID::from_u128(0x783ACA0A_790E_4D7F_8451_AA850511C6B9);
const DXGI_PRESENT_START: u16 = 42;
const DXGI_PRESENT_STOP: u16 = 43;
const D3D9_PRESENT_START: u16 = 1;
const D3D9_PRESENT_STOP: u16 = 2;
/// Mots-clés DXGI : Analytic (bit 63) | Events (bit 0) — comme PresentMon.
const DXGI_KEYWORDS: u64 = 0x8000_0000_0000_0001;
const DXGI_PRESENT_TEST: u32 = 0x1;
const EVENT_HEADER_FLAG_32_BIT_HEADER: u16 = 0x0020;
const INVALID_PROCESSTRACE_HANDLE: u64 = u64::MAX;
/// Tous les CPU écrivent dans un tampon commun : les événements arrivent dans
/// l'ordre chronologique (sinon, un tampon par cœur = livraison dans le désordre).
const EVENT_TRACE_NO_PER_PROCESSOR_BUFFERING: u32 = 0x1000_0000;
/// `FlushTimer` exprimé en millisecondes (Windows 8+).
const EVENT_TRACE_USE_MS_FLUSH_TIMER: u32 = 0x0000_0010;
/// Latence maximale de livraison des événements à l'overlay.
const FLUSH_MS: u32 = 100;

struct Ctx {
    producer: rtrb::Producer<FrameSample>,
    own_pid: u32,
    /// Événements Present reçus (tous processus) : chien de garde "session muette".
    events: Arc<AtomicU64>,
    tracker: PresentTracker,
    /// Copie des compteurs du tracker pour le journal (lue par l'UI).
    counts: Arc<SharedCounts>,
}

#[derive(Default)]
struct SharedCounts {
    frames: AtomicU64,
    failed: AtomicU64,
    nested: AtomicU64,
    lost_stop: AtomicU64,
    start_only: AtomicBool,
}

/// Attente maximale de la fin du thread ETW à l'arrêt. Au-delà, il est
/// abandonné : l'UI ne doit jamais rester bloquée sur `join`.
const STOP_WAIT: Duration = Duration::from_secs(2);

pub struct EtwSession {
    control: CONTROLTRACE_HANDLE,
    name: Vec<u16>,
    props: Vec<u64>,
    trace: PROCESSTRACE_HANDLE,
    thread: Option<JoinHandle<()>>,
    /// Passe à false si `ProcessTrace` se termine (session arrêtée de l'extérieur).
    alive: Arc<AtomicBool>,
    events: Arc<AtomicU64>,
    counts: Arc<SharedCounts>,
    ctx: *mut Ctx,
}

unsafe impl Send for EtwSession {}

#[derive(Debug)]
pub enum StartError {
    AccessDenied,
    Other(u32),
}

/// Prépare un EVENT_TRACE_PROPERTIES suivi du nom de session (aligné sur 8 octets).
fn make_props(name: &[u16]) -> Vec<u64> {
    let total = size_of::<EVENT_TRACE_PROPERTIES>() + name.len() * 2;
    let mut buf = vec![0u64; total.div_ceil(8)];
    let p = buf.as_mut_ptr() as *mut EVENT_TRACE_PROPERTIES;
    unsafe {
        (*p).Wnode.BufferSize = total as u32;
        (*p).Wnode.Flags = WNODE_FLAG_TRACED_GUID;
        (*p).Wnode.ClientContext = 1; // horloge QPC
        (*p).LogFileMode =
            EVENT_TRACE_REAL_TIME_MODE | EVENT_TRACE_NO_PER_PROCESSOR_BUFFERING | EVENT_TRACE_USE_MS_FLUSH_TIMER;
        (*p).FlushTimer = FLUSH_MS;
        (*p).BufferSize = 16; // Ko
        (*p).MinimumBuffers = 8;
        (*p).MaximumBuffers = 64; // marge large : aucun événement perdu en rafale
        (*p).LoggerNameOffset = size_of::<EVENT_TRACE_PROPERTIES>() as u32;
    }
    buf
}

pub fn start(producer: rtrb::Producer<FrameSample>) -> Result<EtwSession, StartError> {
    let name = wide(SESSION_NAME);
    let mut props = make_props(&name);
    let mut control = CONTROLTRACE_HANDLE::default();

    unsafe {
        let mut st = StartTraceW(&mut control, PCWSTR(name.as_ptr()), props.as_mut_ptr() as *mut _);
        if st == ERROR_ALREADY_EXISTS {
            // Session orpheline (crash précédent) : on l'arrête puis on recommence.
            let _ = ControlTraceW(
                CONTROLTRACE_HANDLE::default(),
                PCWSTR(name.as_ptr()),
                props.as_mut_ptr() as *mut _,
                EVENT_TRACE_CONTROL_STOP,
            );
            props = make_props(&name);
            st = StartTraceW(&mut control, PCWSTR(name.as_ptr()), props.as_mut_ptr() as *mut _);
        }
        if st == ERROR_ACCESS_DENIED {
            return Err(StartError::AccessDenied);
        }
        if st != ERROR_SUCCESS {
            return Err(StartError::Other(st.0));
        }

        let enable = |guid: &GUID, keywords: u64| -> WIN32_ERROR {
            EnableTraceEx2(
                control,
                guid,
                EVENT_CONTROL_CODE_ENABLE_PROVIDER.0,
                TRACE_LEVEL_INFORMATION as u8,
                keywords,
                0,
                0,
                None,
            )
        };
        let e1 = enable(&DXGI_PROVIDER, DXGI_KEYWORDS);
        let e2 = enable(&D3D9_PROVIDER, 0);
        if e1 != ERROR_SUCCESS {
            crate::log_warn!("ETW: activation DXGI échouée ({})", e1.0);
        }
        if e2 != ERROR_SUCCESS {
            crate::log_warn!("ETW: activation D3D9 échouée ({})", e2.0);
        }

        let events = Arc::new(AtomicU64::new(0));
        let counts = Arc::new(SharedCounts::default());
        let ctx = Box::into_raw(Box::new(Ctx {
            producer,
            own_pid: std::process::id(),
            events: events.clone(),
            tracker: PresentTracker::new(crate::util::qpc_freq()),
            counts: counts.clone(),
        }));
        let mut logfile = EVENT_TRACE_LOGFILEW {
            LoggerName: PWSTR(name.as_ptr() as *mut u16),
            Context: ctx as *mut c_void,
            ..Default::default()
        };
        logfile.Anonymous1.ProcessTraceMode =
            PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD | PROCESS_TRACE_MODE_RAW_TIMESTAMP;
        logfile.Anonymous2.EventRecordCallback = Some(on_event);

        let trace = OpenTraceW(&mut logfile);
        if trace.Value == INVALID_PROCESSTRACE_HANDLE {
            let _ = ControlTraceW(control, PCWSTR::null(), props.as_mut_ptr() as *mut _, EVENT_TRACE_CONTROL_STOP);
            drop(Box::from_raw(ctx));
            return Err(StartError::Other(windows::Win32::Foundation::GetLastError().0));
        }

        let trace_copy = trace.Value;
        let alive = Arc::new(AtomicBool::new(true));
        let alive_thread = alive.clone();
        let spawned = std::thread::Builder::new().name("etw".into()).spawn(move || {
            let h = PROCESSTRACE_HANDLE { Value: trace_copy };
            let _ = ProcessTrace(&[h], None, None);
            alive_thread.store(false, Ordering::Release);
        });
        let thread = match spawned {
            Ok(t) => Some(t),
            Err(e) => {
                // Sans consommateur, la session tournerait à vide : on la ferme.
                crate::log_error!("ETW: thread de lecture impossible à créer : {e}");
                let _ = CloseTrace(trace);
                let _ = ControlTraceW(control, PCWSTR::null(), props.as_mut_ptr() as *mut _, EVENT_TRACE_CONTROL_STOP);
                drop(Box::from_raw(ctx));
                return Err(StartError::Other(0));
            }
        };

        crate::log_info!("ETW: session « {SESSION_NAME} » démarrée");
        Ok(EtwSession { control, name, props, trace, thread, alive, events, counts, ctx })
    }
}

/// Appelé par `ProcessTrace` sur le thread ETW, pour chaque événement.
/// Chemin chaud : quelques comparaisons, aucune allocation.
unsafe extern "system" fn on_event(rec: *mut EVENT_RECORD) {
    let rec = unsafe { &*rec };
    let h = &rec.EventHeader;
    let id = h.EventDescriptor.Id;
    let dxgi = h.ProviderId == DXGI_PROVIDER;
    let d3d9 = !dxgi && h.ProviderId == D3D9_PROVIDER;
    let start = (dxgi && id == DXGI_PRESENT_START) || (d3d9 && id == D3D9_PRESENT_START);
    let stop = (dxgi && id == DXGI_PRESENT_STOP) || (d3d9 && id == D3D9_PRESENT_STOP);
    if !(start || stop) || rec.UserContext.is_null() {
        return;
    }
    let ctx = unsafe { &mut *(rec.UserContext as *mut Ctx) };
    let pid = h.ProcessId;
    if pid == 0 || pid == ctx.own_pid {
        return;
    }
    let data = rec.UserData as *const u8;
    let len = if data.is_null() { 0 } else { rec.UserDataLength as usize };

    let frame = if start {
        ctx.events.fetch_add(1, Ordering::Relaxed);
        // Payload (DXGI et D3D9) : [pointeur swapchain][Flags u32]...
        let ptr_size = if h.Flags & EVENT_HEADER_FLAG_32_BIT_HEADER != 0 { 4 } else { 8 };
        let mut swapchain = 0u64;
        if len >= ptr_size + 4 {
            swapchain = unsafe {
                if ptr_size == 8 {
                    std::ptr::read_unaligned(data as *const u64)
                } else {
                    std::ptr::read_unaligned(data as *const u32) as u64
                }
            };
            // Present "TEST" = sonde d'occlusion, ne produit pas d'image (et
            // n'est pas suivi : son Stop sera ignoré, faute de Start connu).
            let flags = unsafe { std::ptr::read_unaligned(data.add(ptr_size) as *const u32) };
            if dxgi && flags & DXGI_PRESENT_TEST != 0 {
                return;
            }
        }
        ctx.tracker.on_start(h.ThreadId, FrameSample { pid, swapchain, qpc: h.TimeStamp })
    } else {
        // Payload : [Result u32] (HRESULT du Present).
        let result = if len >= 4 { unsafe { std::ptr::read_unaligned(data as *const u32) } } else { 0 };
        ctx.tracker.on_stop(h.ThreadId, result)
    };
    if let Some(f) = frame {
        let _ = ctx.producer.push(f);
    }
    let c = &ctx.tracker.counts;
    ctx.counts.frames.store(c.frames, Ordering::Relaxed);
    ctx.counts.failed.store(c.failed, Ordering::Relaxed);
    ctx.counts.nested.store(c.nested, Ordering::Relaxed);
    ctx.counts.lost_stop.store(c.lost_stop, Ordering::Relaxed);
    ctx.counts.start_only.store(ctx.tracker.start_only(), Ordering::Relaxed);
}

impl EtwSession {
    /// false si la session s'est arrêtée toute seule (à relancer).
    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire)
    }

    /// Nombre d'événements Present reçus depuis le démarrage (tous processus).
    pub fn event_count(&self) -> u64 {
        self.events.load(Ordering::Relaxed)
    }

    /// Compteurs d'appariement Start/Stop (journal de diagnostic) et mode de
    /// repli « Present_Start seul ».
    pub fn present_counts(&self) -> (Counts, bool) {
        let c = &self.counts;
        (
            Counts {
                frames: c.frames.load(Ordering::Relaxed),
                failed: c.failed.load(Ordering::Relaxed),
                nested: c.nested.load(Ordering::Relaxed),
                lost_stop: c.lost_stop.load(Ordering::Relaxed),
            },
            c.start_only.load(Ordering::Relaxed),
        )
    }

    /// (événements perdus, tampons temps réel perdus) selon Windows : signe
    /// d'une session saturée. `None` si la requête échoue.
    pub fn lost_counts(&self) -> Option<(u32, u32)> {
        let mut props = make_props(&self.name);
        let st = unsafe {
            ControlTraceW(self.control, PCWSTR::null(), props.as_mut_ptr() as *mut _, EVENT_TRACE_CONTROL_QUERY)
        };
        if st != ERROR_SUCCESS {
            return None;
        }
        let p = props.as_ptr() as *const EVENT_TRACE_PROPERTIES;
        Some(unsafe { ((*p).EventsLost, (*p).RealTimeBuffersLost) })
    }
}

impl Drop for EtwSession {
    fn drop(&mut self) {
        unsafe {
            let _ = ControlTraceW(
                self.control,
                PCWSTR(self.name.as_ptr()),
                self.props.as_mut_ptr() as *mut _,
                EVENT_TRACE_CONTROL_STOP,
            );
            let _ = CloseTrace(self.trace);
        }
        // ProcessTrace rend la main dès la session arrêtée. S'il ne le fait pas,
        // on ne bloque pas l'UI : le thread et son contexte sont abandonnés
        // (fuite volontaire de quelques Ko, jamais de use-after-free).
        if let Some(t) = self.thread.take() {
            let deadline = Instant::now() + STOP_WAIT;
            while !t.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            if !t.is_finished() {
                crate::log_error!("ETW: le thread de lecture ne s'arrête pas, abandonné");
                return;
            }
            let _ = t.join();
        }
        unsafe { drop(Box::from_raw(self.ctx)) };
        crate::log_info!("ETW: session arrêtée");
    }
}

/// Démarre la capture et met à jour le statut partagé.
pub fn start_with_status(producer: rtrb::Producer<FrameSample>, shared: &Arc<Shared>) -> Option<EtwSession> {
    match start(producer) {
        Ok(s) => {
            shared.set_fps_status(FpsStatus::Running);
            Some(s)
        }
        Err(StartError::AccessDenied) => {
            crate::log_warn!(
                "ETW: accès refusé. Ajoutez votre compte au groupe « Utilisateurs du journal de performances » \
                 (S-1-5-32-559) puis rouvrez la session Windows, ou lancez en administrateur."
            );
            shared.set_fps_status(FpsStatus::AccessDenied);
            None
        }
        Err(StartError::Other(code)) => {
            crate::log_error!("ETW: échec du démarrage (code {code})");
            shared.set_fps_status(FpsStatus::Error);
            None
        }
    }
}
