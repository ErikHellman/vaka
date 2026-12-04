//! Native crash minidumps (Breakpad, Crashpad, Sentry-native and other `MDMP` writers).
//!
//! `POST /ingest/v1/minidump` takes the Breakpad/Crashpad upload form: the dump in the
//! `upload_file_minidump` part, annotations as text fields, and optional extra files. The dump is
//! stored as an event attachment (kind `minidump`) right away; a worker stack-walks it with
//! rust-minidump, using Breakpad `.sym` files uploaded as native debug files for unwind info and
//! names, and turns the crashing thread into an ordinary error event. Frames keep their
//! instruction addresses and the event carries the module list as debug images, so ELF, Mach-O
//! and PDB debug files symbolicate the frames through the usual native path.

use crate::db::RowExt;
use crate::models::{DebugImage, Device, ErrorItem, ExceptionData, Frame, SdkInfo, UserRef};
use crate::state::AppState;
use crate::util::{now_ms, truncate};
use minidump::{Minidump, MinidumpModuleList, Module};
use minidump_unwind::symbols::{FileError, FileKind, LocateSymbolsResult, SymbolError, SymbolFile, SymbolSupplier, Symbolizer};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::str::FromStr;

/// Largest minidump (`VAKA_MINIDUMP_MAX_MB`, default 50).
pub fn max_bytes() -> usize {
    static V: once_cell::sync::Lazy<usize> = once_cell::sync::Lazy::new(|| {
        std::env::var("VAKA_MINIDUMP_MAX_MB").ok().and_then(|v| v.trim().parse::<usize>().ok()).filter(|v| *v > 0).unwrap_or(50) * 1024 * 1024
    });
    *V
}

pub fn is_minidump(b: &[u8]) -> bool {
    b.starts_with(b"MDMP")
}

/// Event fields from the upload form's text fields (annotations) Breakpad, Crashpad and
/// Electron clients send. Unknown fields become tags.
pub fn meta_from_fields(fields: &BTreeMap<String, String>, sdk: &SdkInfo, country: &str, user_agent: &str) -> Value {
    let get = |keys: &[&str]| keys.iter().find_map(|k| fields.get(*k).filter(|v| !v.trim().is_empty()).cloned());
    let known = [
        "event_id", "release", "sentry[release]", "ver", "version", "_version", "environment", "sentry[environment]", "user_id", "sentry[user][id]",
        "prod", "_productName", "platform", "session_id", "guid",
    ];
    let tags: BTreeMap<String, String> = fields
        .iter()
        .filter(|(k, _)| !known.contains(&k.as_str()))
        .take(50)
        .map(|(k, v)| (truncate(k, 64), truncate(v, 256)))
        .collect();
    let release = get(&["release", "sentry[release]"]).or_else(|| {
        let v = get(&["ver", "version", "_version"])?;
        Some(match get(&["prod", "_productName"]) {
            Some(p) => format!("{p}@{v}"),
            None => v,
        })
    });
    json!({
        "release": release,
        "environment": get(&["environment", "sentry[environment]"]),
        "user_id": get(&["user_id", "sentry[user][id]"]),
        "session_id": get(&["session_id"]),
        "product": get(&["prod", "_productName"]),
        "tags": tags,
        "sdk": {"name": sdk.name, "version": sdk.version},
        "country": country,
        "user_agent": user_agent,
    })
}

/// Breakpad symbol files uploaded as native debug files, by debug id.
struct UploadedSymbols {
    by_debug_id: HashMap<String, String>,
}

#[async_trait::async_trait]
impl SymbolSupplier for UploadedSymbols {
    async fn locate_symbols(&self, module: &(dyn Module + Sync)) -> Result<LocateSymbolsResult, SymbolError> {
        let id = module.debug_identifier().ok_or(SymbolError::MissingDebugFileOrId)?;
        let path = self.by_debug_id.get(&id.to_string().to_lowercase()).ok_or(SymbolError::NotFound)?;
        let bytes = std::fs::read(path)?;
        Ok(LocateSymbolsResult { symbols: SymbolFile::from_bytes(&bytes)?, extra_debug_info: None })
    }

    async fn locate_file(&self, _module: &(dyn Module + Sync), _kind: FileKind) -> Result<PathBuf, FileError> {
        Err(FileError::NotFound)
    }
}

/// Breakpad `.sym` debug files (text starting with `MODULE `) for the dump's modules.
async fn breakpad_files(state: &AppState, project_id: &str, debug_ids: &[String]) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for d in debug_ids {
        let Ok(Some(r)) = sqlx::query("SELECT path FROM artifacts WHERE project_id = $1 AND debug_id = $2 AND kind = 'native' ORDER BY created_at DESC LIMIT 1")
            .bind(project_id)
            .bind(d)
            .fetch_optional(&state.db)
            .await
        else {
            continue;
        };
        let path = r.s("path");
        if !crate::s3::ensure_local(state, &path).await {
            continue;
        }
        let mut head = [0u8; 7];
        let is_sym = match std::fs::File::open(&path) {
            Ok(mut f) => std::io::Read::read_exact(&mut f, &mut head).is_ok() && &head == b"MODULE ",
            Err(_) => false,
        };
        if is_sym {
            out.insert(d.clone(), path);
        }
    }
    out
}

/// Normalized debug ids of a dump's modules.
pub fn module_debug_ids(bytes: &[u8]) -> Vec<String> {
    let Ok(dump) = Minidump::read(bytes) else { return vec![] };
    let Ok(modules) = dump.get_stream::<MinidumpModuleList>() else { return vec![] };
    modules.iter().filter_map(|m| m.debug_identifier()).map(|d| d.to_string().to_lowercase()).collect()
}

/// Paths of system libraries: frames in them are not in-app.
fn is_system_module(path: &str) -> bool {
    let p = path.replace('\\', "/").to_lowercase();
    ["/usr/lib/", "/lib/", "/lib64/", "/usr/lib64/", "/system/", "/usr/lib/system/", "c:/windows/", "/apex/", "/vendor/lib"].iter().any(|s| p.starts_with(s))
        || p.contains("/windows/system32/")
        || p.ends_with("/libc.so.6")
}

fn hex(a: u64) -> String {
    format!("0x{a:x}")
}

/// Stack-walk a minidump into an error event. Blocking: run it off the async runtime.
pub fn process(bytes: &[u8], symbols: HashMap<String, String>, meta: &Value) -> anyhow::Result<ErrorItem> {
    let dump = Minidump::read(bytes).map_err(|e| anyhow::anyhow!("not a readable minidump: {e}"))?;
    let provider = Symbolizer::new(UploadedSymbols { by_debug_id: symbols });
    let ps = futures::executor::block_on(minidump_processor::process_minidump(&dump, &provider)).map_err(|e| anyhow::anyhow!("stack walk failed: {e}"))?;

    let thread_idx = ps.requesting_thread.filter(|i| *i < ps.threads.len()).or(if ps.threads.is_empty() { None } else { Some(0) });
    let mut frames = Vec::new();
    let mut thread_name = None;
    if let Some(t) = thread_idx.and_then(|i| ps.threads.get(i)) {
        thread_name = t.thread_name.clone();
        for f in t.frames.iter().take(256) {
            let (package, image_addr, in_app) = match &f.module {
                Some(m) => (Some(m.code_file().to_string()), Some(hex(m.base_address())), Some(!is_system_module(&m.code_file()))),
                None => (None, None, Some(false)),
            };
            for inl in &f.inlines {
                frames.push(Frame {
                    function: Some(inl.function_name.clone()),
                    filename: inl.source_file_name.clone(),
                    abs_path: inl.source_file_name.clone(),
                    lineno: inl.source_line,
                    instruction_addr: Some(hex(f.instruction)),
                    image_addr: image_addr.clone(),
                    package: package.clone(),
                    in_app,
                    ..Default::default()
                });
            }
            frames.push(Frame {
                function: f.function_name.clone(),
                filename: f.source_file_name.clone(),
                abs_path: f.source_file_name.clone(),
                lineno: f.source_line,
                instruction_addr: Some(hex(f.instruction)),
                image_addr,
                package,
                in_app,
                ..Default::default()
            });
        }
    }

    let (ty, value) = match &ps.exception_info {
        Some(e) => {
            let reason = e.reason.to_string();
            let mut v = format!("Fatal error: {reason} at {}", hex(e.address.0));
            if let Some(a) = &ps.assertion {
                v.push_str(&format!(" ({})", truncate(a, 500)));
            }
            (reason, v)
        }
        None => match &ps.assertion {
            Some(a) => ("Assertion".to_string(), truncate(a, 1000)),
            None => ("Minidump".to_string(), "Process dump without an exception (written on request)".to_string()),
        },
    };
    let os = ps.system_info.os.long_name().to_string();
    let kind = match os.as_str() {
        "Windows NT" | "Windows" => "pe",
        "Mac OS X" | "iOS" | "macOS" => "macho",
        _ => "elf",
    };
    let images: Vec<DebugImage> = ps
        .modules
        .iter()
        .map(|m| DebugImage {
            ty: kind.into(),
            debug_id: m.debug_identifier().map(|d| d.to_string().to_lowercase()),
            code_id: m.code_identifier().map(|c| c.to_string()),
            code_file: Some(m.code_file().to_string()),
            image_addr: Some(hex(m.base_address())),
            image_size: Some(m.size()),
        })
        .collect();

    let mut tags: BTreeMap<String, Value> = meta["tags"].as_object().map(|o| o.iter().map(|(k, v)| (k.clone(), v.clone())).collect()).unwrap_or_default();
    if let Some(c) = &ps.crashpad_info {
        for (k, v) in c.simple_annotations.iter().take(50) {
            tags.entry(truncate(k, 64)).or_insert_with(|| json!(truncate(v, 256)));
        }
    }
    tags.insert("cpu".into(), json!(ps.system_info.cpu.to_string()));
    if let Some(n) = thread_name.filter(|n| !n.is_empty()) {
        tags.insert("thread".into(), json!(truncate(&n, 128)));
    }
    tags.insert("minidump".into(), json!("true"));
    let s = |k: &str| meta[k].as_str().filter(|v| !v.is_empty()).map(String::from);
    // The dump's own time, unless it is implausible (clock wrong, or a report held back for over
    // 30 days): then the receive time, so the event isn't dropped by retention right away.
    let timestamp = ps.time.duration_since(std::time::UNIX_EPOCH).ok().map(|d| d.as_millis() as i64).filter(|t| *t > now_ms() - 30 * 86_400_000 && *t <= now_ms() + 60_000);
    Ok(ErrorItem {
        timestamp: timestamp.map(|t| json!(t as f64 / 1000.0)),
        level: Some("fatal".into()),
        platform: Some("native".into()),
        release: s("release"),
        environment: s("environment"),
        handled: Some(false),
        fatal: Some(true),
        exceptions: vec![ExceptionData { ty: truncate(&ty, 200), value: truncate(&value, 2000), module: None, stacktrace: frames }],
        tags,
        contexts: Some(json!({
            "os": {"name": os, "version": ps.system_info.os_version, "build": ps.system_info.os_build},
            "cpu": {"arch": ps.system_info.cpu.to_string(), "count": ps.system_info.cpu_count},
            "minidump": {"threads": ps.threads.len(), "modules": ps.modules.iter().count()},
        })),
        user: s("user_id").map(|id| UserRef { id: Some(id) }),
        session_id: s("session_id"),
        device: Some(Device { os_name: Some(os.clone()), os_version: ps.system_info.os_version.clone(), app_version: None, model: None }),
        debug_images: images,
        ..Default::default()
    })
}

/// Stack-walk pending minidumps and hand the resulting events to the processor.
pub async fn process_pending(state: &AppState) -> anyhow::Result<()> {
    let rows = sqlx::query("SELECT id, project_id, event_id, path, meta, attempts FROM event_attachments WHERE state = 'minidump_pending' ORDER BY created_at LIMIT 10")
        .fetch_all(&state.db)
        .await?;
    for r in rows {
        let id = r.s("id");
        let attempts = r.i("attempts") + 1;
        sqlx::query("UPDATE event_attachments SET attempts = $1 WHERE id = $2").bind(attempts).bind(&id).execute(&state.db).await?;
        let Some(project) = crate::projects::find(state, &r.s("project_id")).await? else {
            continue;
        };
        let path = r.s("path");
        let mut meta: Value = serde_json::from_str(&r.s("meta")).unwrap_or(json!({}));
        let result = if crate::s3::ensure_local(state, &path).await {
            match tokio::fs::read(&path).await {
                Ok(bytes) => {
                    let ids = module_debug_ids(&bytes);
                    let symbols = breakpad_files(state, &project.id, &ids).await;
                    let meta2 = meta.clone();
                    tokio::task::spawn_blocking(move || process(&bytes, symbols, &meta2))
                        .await
                        .map_err(|e| anyhow::anyhow!("stack walk crashed: {e}"))
                        .and_then(|r| r)
                }
                Err(e) => Err(anyhow::anyhow!("reading the dump failed: {e}")),
            }
        } else if attempts < 5 {
            continue; // the file may still be on its way from S3
        } else {
            Err(anyhow::anyhow!("the minidump file is missing"))
        };
        let (item, new_state) = match result {
            Ok(item) => (item, "pending"),
            Err(e) => {
                tracing::warn!("minidump {id} failed: {e:#}");
                meta["error"] = json!(e.to_string());
                // Keep the crash visible even when the dump can't be walked.
                let s = |k: &str| meta[k].as_str().filter(|v| !v.is_empty()).map(String::from);
                let item = ErrorItem {
                    level: Some("fatal".into()),
                    platform: Some("native".into()),
                    release: s("release"),
                    environment: s("environment"),
                    handled: Some(false),
                    fatal: Some(true),
                    exceptions: vec![ExceptionData { ty: "Minidump".into(), value: format!("Native crash; the minidump could not be processed: {e}"), ..Default::default() }],
                    user: s("user_id").map(|id| UserRef { id: Some(id) }),
                    tags: BTreeMap::from([("minidump".to_string(), json!("unprocessed"))]),
                    ..Default::default()
                };
                (item, "minidump_failed")
            }
        };
        let mut item = item;
        item.event_id = Some(r.s("event_id"));
        let sdk = SdkInfo {
            name: meta["sdk"]["name"].as_str().filter(|s| !s.is_empty()).unwrap_or("minidump").to_string(),
            version: meta["sdk"]["version"].as_str().unwrap_or("").to_string(),
        };
        let work = crate::processor::Work::Error {
            project,
            item: Box::new(item),
            country: meta["country"].as_str().unwrap_or("").to_string(),
            user_agent: meta["user_agent"].as_str().unwrap_or("").to_string(),
            sdk,
            received_at: now_ms(),
        };
        if state.work_tx.send(work).await.is_err() {
            anyhow::bail!("processing queue closed");
        }
        sqlx::query("UPDATE event_attachments SET state = $1, meta = $2 WHERE id = $3").bind(new_state).bind(meta.to_string()).bind(&id).execute(&state.db).await?;
    }
    Ok(())
}

/// Parse a debug id the way minidumps print them (`<GUID><age>` Breakpad form or UUID form).
#[allow(dead_code)]
pub fn parse_debug_id(s: &str) -> Option<String> {
    symbolic::common::DebugId::from_breakpad(s).or_else(|_| symbolic::common::DebugId::from_str(s)).ok().map(|d| d.to_string().to_lowercase())
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use minidump_synth::*;
    use test_assembler::*;

    pub const GUID: [u8; 16] = [0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff, 0x00];
    pub const DEBUG_ID: &str = "44332211-6655-8877-99aa-bbccddeeff00-1";
    pub const SYM: &str = "MODULE windows x86_64 443322116655887799AABBCCDDEEFF001 crashy.pdb\n\
FILE 0 c:\\src\\crashy\\main.c\n\
FUNC 1000 100 0 write_config\n\
1000 80 42 0\n\
1080 80 43 0\n\
FUNC 2000 100 0 main\n\
2000 100 77 0\n\
STACK CFI INIT 1000 100 .cfa: $rsp 8 + .ra: .cfa -8 + ^\n\
STACK CFI INIT 2000 100 .cfa: $rsp 8 + .ra: .cfa -8 + ^\n";

    /// A Windows x86-64 dump: `crashy.exe` at 0x400000 crashed in write_config (0x401010),
    /// called from main (0x402020).
    pub fn synthetic_dump() -> Vec<u8> {
        let e = Endian::Little;
        let name = DumpString::new("c:\\app\\crashy.exe", e);
        let cv = Section::with_endian(e).D32(0x5344_5352).append_bytes(&GUID).D32(1).append_bytes(b"crashy.pdb\0");
        let module = minidump_synth::Module::new(e, 0x400000, 0x10000, &name, 0xb1054d2a, 0x34571371, None).cv_record(&cv);
        let stack = Section::with_endian(e).D64(0x402020).D64(0).D64(0);
        let stack = Memory::with_section(stack, 0x7000_0000);
        let ctx = amd64_context(e, 0x401010, 0x7000_0000);
        let thread = Thread::new(e, 7, &stack, &ctx);
        let mut ex = Exception::new(e);
        ex.thread_id = 7;
        ex.exception_record.exception_code = 0xc000_0005; // EXCEPTION_ACCESS_VIOLATION
        ex.exception_record.exception_address = 0x401010;
        ex.exception_record.number_parameters = 2;
        ex.exception_record.exception_information[1] = 0x10;
        let sys = SystemInfo::new(e).set_processor_architecture(9).set_platform_id(2); // AMD64, Windows NT
        SynthMinidump::with_endian(e)
            .add_module(module)
            .add_thread(thread)
            .add_memory(stack)
            .add(name)
            .add(cv)
            .add(ctx)
            .add_exception(ex)
            .add_system_info(sys)
            .finish()
            .unwrap()
    }

    #[test]
    fn walks_a_dump() {
        let dump = synthetic_dump();
        assert!(is_minidump(&dump));
        let ids = module_debug_ids(&dump);
        assert_eq!(ids, vec![DEBUG_ID.to_string()]);
        assert_eq!(parse_debug_id("443322116655887799AABBCCDDEEFF001").as_deref(), Some(DEBUG_ID));

        // Without symbols: addresses and images only.
        let meta = meta_from_fields(&BTreeMap::from([("ver".into(), "1.2.3".into()), ("prod".into(), "Crashy".into()), ("channel".into(), "beta".into())]), &SdkInfo::default(), "", "");
        let item = process(&dump, HashMap::new(), &meta).unwrap();
        let ex = &item.exceptions[0];
        assert!(ex.ty.contains("EXCEPTION_ACCESS_VIOLATION"), "{}", ex.ty);
        assert_eq!(ex.stacktrace[0].instruction_addr.as_deref(), Some("0x401010"));
        assert_eq!(ex.stacktrace[0].package.as_deref(), Some("c:\\app\\crashy.exe"));
        assert_eq!(item.release.as_deref(), Some("Crashy@1.2.3"));
        assert_eq!(item.tags["channel"], json!("beta"));
        assert_eq!(item.debug_images[0].debug_id.as_deref(), Some(DEBUG_ID));
        assert_eq!(item.debug_images[0].ty, "pe");

        // With a Breakpad .sym: names, lines and CFI unwinding into main.
        let dir = std::env::temp_dir().join(format!("vaka-sym-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let sym = dir.join("crashy.sym");
        std::fs::write(&sym, SYM).unwrap();
        let item = process(&dump, HashMap::from([(DEBUG_ID.to_string(), sym.to_string_lossy().into_owned())]), &meta).unwrap();
        let frames = &item.exceptions[0].stacktrace;
        assert_eq!(frames[0].function.as_deref(), Some("write_config"));
        assert_eq!(frames[0].lineno, Some(42));
        assert_eq!(frames[1].function.as_deref(), Some("main"));
        assert_eq!(frames[0].in_app, Some(true));
        if let Ok(out) = std::env::var("VAKA_WRITE_MINIDUMP_FIXTURE") {
            std::fs::write(format!("{out}/crashy.dmp"), &dump).unwrap();
            std::fs::write(format!("{out}/crashy.sym"), SYM).unwrap();
        }
    }

    #[test]
    fn system_modules() {
        assert!(is_system_module("/usr/lib/x86_64-linux-gnu/libc.so.6"));
        assert!(is_system_module("C:\\Windows\\System32\\ntdll.dll"));
        assert!(!is_system_module("/opt/myapp/bin/myapp"));
    }
}
