//! Lyric timing and scenes from timed lines. Port of `agent_api/orchestrator/lyrics_orchestrator.py`.
//!
//! `lyrics.align` times the song's words with ElevenLabs Scribe when a key is saved, else with local Stable-ts, runs the pack's timestamp workflow in
//! ComfyUI to match them to the pasted lyrics, saves the timed lines and writes the words onto the scenes already on the timeline.
//! `timeline.from_lines` turns timed lines into scenes, then applies the minimum and maximum scene length.

#![allow(clippy::result_large_err)]

use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, State};
use axum::Json;
use h3_builder::{audio_mask, elevenlabs};
use h3_core::lyric_scenes::{is_instrumental_lyric_text, DEFAULT_INSTRUMENTAL_TEXT};
use h3_core::pyval::{round_to, text_or_empty, truthy, Obj};
use h3_core::timed_lines::{apply_lyric_sections, build_scenes_from_payload, clean_timed_words, lyrics_for_scenes, parse_timestamped_lyrics_output, BuildParams};
use h3_jobs::{Handler, JobCtx, JobError, ProgressUpdate};
use h3_project::{atomic_write_json, load_session, persist_session, Stamp};
use serde_json::{json, Value};

use crate::app::{body_object, AppState, Shared};
use crate::edit_routes::new_scene_id;
use crate::error::{ApiError, ApiResult};
use crate::job_handlers::{context_for, fail};
use crate::speaking_routes::elevenlabs_key;
use crate::views::resolve_project;
use crate::vrgdg::audio_mask::demucs_in_comfy;
use crate::vrgdg::speaking::Network;

pub const LYRICS_ALIGN: &str = "lyrics.align";
pub const TIMELINE_FROM_LINES: &str = "timeline.from_lines";

const PAYLOAD_FILE: &str = "timestamped_lyrics.json";
const SEGMENT_MODES: [&str; 4] = ["whisper_chunks", "reference_lines", "exact_reference_lines", "reference_stanzas"];
const REFERENCE_UNIT_MODES: [&str; 3] = ["reference_lines", "exact_reference_lines", "reference_stanzas"];

type Run = fn(Arc<AppState>, JobCtx) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value, JobError>> + Send>>;

pub fn register(state: &Arc<AppState>) {
    let table: [(&str, Run); 2] = [(LYRICS_ALIGN, |s, c| Box::pin(align_job(s, c))), (TIMELINE_FROM_LINES, |s, c| Box::pin(from_lines_job(s, c)))];
    for (kind, run) in table {
        let owned = Arc::clone(state);
        let handler: Handler = Arc::new(move |ctx| run(Arc::clone(&owned), ctx));
        state.jobs.register(kind, handler);
    }
}

/// Time the project lyrics against the song, as a job.
pub async fn align_route(State(state): Shared, Path(pid): Path<String>, body: Option<Json<Value>>) -> ApiResult {
    submit(&state, LYRICS_ALIGN, &pid, body).await
}

/// Create the timeline scenes from the lyrics, as a job.
pub async fn from_lines_route(State(state): Shared, Path(pid): Path<String>, body: Option<Json<Value>>) -> ApiResult {
    submit(&state, TIMELINE_FROM_LINES, &pid, body).await
}

async fn submit(state: &AppState, kind: &str, pid: &str, body: Option<Json<Value>>) -> ApiResult {
    let params = body_object(body)?;
    crate::app::load(state, pid).await?;
    let job = state.jobs.submit(kind, Some(pid), Value::Object(params), true)?;
    Ok(crate::app::job_response(&job))
}

fn validation(message: impl Into<String>) -> JobError {
    fail(ApiError::validation(message))
}

fn internal(e: impl std::fmt::Display) -> JobError {
    fail(ApiError::internal(e.to_string()))
}

fn payload_path(folder: &FsPath) -> PathBuf {
    folder.join("project_context").join(PAYLOAD_FILE)
}

fn flag(params: &Value, key: &str, default: bool) -> bool {
    params.get(key).map_or(default, truthy)
}

fn number(params: &Value, key: &str, default: f64) -> f64 {
    params.get(key).and_then(Value::as_f64).unwrap_or(default)
}

fn session_audio_path(session: &Obj) -> String {
    let candidates: Vec<String> = ["audio_path", "audio_file"].iter().map(|k| text_or_empty(session.get(*k)).trim().to_string()).filter(|p| !p.is_empty()).collect();
    candidates.iter().find(|p| FsPath::new(p).is_file()).or(candidates.first()).cloned().unwrap_or_default()
}

/// The pasted lyrics: the Line Mapping text, else the project's saved lyrics file.
fn project_reference_lyrics(session: &Obj, folder: &FsPath) -> String {
    let mapper = session.get("lyric_mapper").and_then(Value::as_object);
    let from_mapper = mapper.map(|m| text_or_empty(m.get("source_text"))).filter(|t| truthy(&json!(t))).unwrap_or_default();
    let first = if from_mapper.is_empty() { text_or_empty(session.get("canonical_lyrics")) } else { from_mapper };
    if !first.trim().is_empty() {
        return first.trim().to_string();
    }
    for candidate in [folder.join("project_context").join("full_lyrics.txt"), folder.join("full_lyrics.txt")] {
        if let Ok(text) = std::fs::read_to_string(&candidate) {
            if !text.trim().is_empty() {
                return text.trim().to_string();
            }
        }
    }
    String::new()
}

/// What the timestamp workflow and the scene builder both need, checked.
fn alignment_request(session: &Obj, folder: &FsPath, params: &Value, onto_scenes: bool) -> Result<Obj, JobError> {
    let given = text_or_empty(params.get("audio_path")).trim().trim_matches('"').to_string();
    let audio = if given.is_empty() { session_audio_path(session) } else { given };
    if audio.is_empty() || !FsPath::new(&audio).is_file() {
        return Err(validation("The project has no audio file to time the lyrics against. Attach audio first."));
    }
    let given_lyrics = text_or_empty(params.get("reference_lyrics")).trim().to_string();
    let lyrics = if given_lyrics.is_empty() { project_reference_lyrics(session, folder) } else { given_lyrics };
    // Without lyrics the words are transcribed from the song.
    let usual = if lyrics.is_empty() { "whisper_chunks" } else { "reference_lines" };
    let mut mode = Some(text_or_empty(params.get("segment_mode")).trim().to_lowercase()).filter(|m| !m.is_empty()).unwrap_or_else(|| usual.into());
    if !SEGMENT_MODES.contains(&mode.as_str()) {
        return Err(validation(format!("segment_mode must be one of: {}.", SEGMENT_MODES.join(", "))));
    }
    if onto_scenes {
        // The scenes exist already, so every word needs its heard time (Transcribe Existing Scenes).
        mode = if lyrics.is_empty() { "whisper_chunks" } else { "reference_scene_words" }.into();
    } else if mode != "whisper_chunks" && lyrics.is_empty() {
        return Err(validation("Reference lyrics are needed for this segment mode. Set the project lyrics first."));
    }
    let text = |key: &str, default: &str| Some(text_or_empty(params.get(key))).filter(|t| !t.is_empty()).unwrap_or_else(|| default.to_string());
    let mut request = Obj::new();
    request.insert("audio_path".into(), json!(audio));
    request.insert("reference_lyrics".into(), json!(lyrics));
    request.insert("language".into(), json!(text("language", "english")));
    request.insert("segment_mode".into(), json!(mode));
    request.insert("include_instrumental_gaps".into(), json!(flag(params, "include_instrumental_gaps", true)));
    request.insert("instrumental_text".into(), json!(text("instrumental_text", DEFAULT_INSTRUMENTAL_TEXT)));
    request.insert("min_gap_seconds".into(), json!(number(params, "min_gap_seconds", 2.0)));
    request.insert("min_scene_seconds".into(), json!(number(params, "min_scene_seconds", 1.0)));
    request.insert("max_scene_seconds".into(), json!(number(params, "max_scene_seconds", 8.0)));
    request.insert("vocal_tail_padding_seconds".into(), json!(number(params, "vocal_tail_padding_seconds", 0.6)));
    request.insert("model_name".into(), json!(text("model_name", "large-v3")));
    Ok(request)
}

async fn read_session(folder: &FsPath) -> Result<h3_project::LoadedSession, JobError> {
    let folder = folder.to_path_buf();
    tokio::task::spawn_blocking(move || load_session(&folder)).await.map_err(internal)?.map_err(internal)
}

/// The song's vocals from `project_audio/stems`, splitting the song first when they are missing or older.
async fn vocal_stem(state: &AppState, folder: &FsPath, audio: &str) -> Result<PathBuf, String> {
    let stems = folder.join("project_audio").join("stems");
    let vocals = stems.join("vocals.wav");
    let source = std::fs::read_to_string(stems.join("stems.json")).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).map(|v| text_or_empty(v.get("source_path"))).unwrap_or_default();
    let full = |path: &str| h3_core::abspath::absolute(path).ok().map(|p| p.to_string_lossy().to_lowercase());
    let same = !source.is_empty() && full(&source) == full(audio);
    let modified = |path: &FsPath| std::fs::metadata(path).and_then(|m| m.modified()).ok();
    if same && vocals.is_file() && modified(&vocals) >= modified(FsPath::new(audio)) {
        return Ok(vocals);
    }
    let mut request = Obj::new();
    request.insert("project_folder".into(), json!(folder.display().to_string()));
    request.insert("audio_path".into(), json!(audio));
    let env = state.builder_env();
    let base = state.cfg.comfy_base().to_string();
    let handle = tokio::runtime::Handle::current();
    let split = tokio::task::spawn_blocking(move || {
        let separator = |context: &FsPath, model: &str, device: &str| handle.block_on(demucs_in_comfy(&base, &env, context, model, device));
        audio_mask::separate_project_audio(&env, &request, &separator)
    })
    .await
    .map_err(|e| e.to_string())??;
    let path = text_or_empty(split.get("vocals_path"));
    if path.is_empty() {
        return Err("The song could not be split into vocals".into());
    }
    Ok(PathBuf::from(path))
}

/// Scribe's words for the song. The vocals go up as a mono MP3, which is much smaller than the WAV.
async fn scribe_words(state: &AppState, folder: &FsPath, key: &str, audio: &str) -> Result<Vec<Value>, String> {
    let vocals = vocal_stem(state, folder, audio).await?;
    let tools = state.builder_env().tools()?;
    let mp3 = tokio::task::spawn_blocking(move || -> Result<Vec<u8>, String> {
        let target = vocals.with_file_name("scribe_upload.mp3");
        let mut args: Vec<String> = ["-v", "error", "-y", "-i"].map(String::from).to_vec();
        args.push(vocals.display().to_string());
        args.extend(["-vn", "-ac", "1", "-b:a", "128k"].map(String::from));
        args.push(target.display().to_string());
        let output = h3_media::tools::run(&tools.ffmpeg, &args).map_err(|e| e.to_string())?;
        if !output.status.success() {
            return Err("ffmpeg could not prepare the audio for ElevenLabs".into());
        }
        let bytes = std::fs::read(&target).map_err(|e| e.to_string());
        std::fs::remove_file(&target).ok();
        bytes
    })
    .await
    .map_err(|e| e.to_string())??;
    elevenlabs::transcribe_words(&Network, key, mp3).await
}

/// Words already timed, where they came from (`provided`, `elevenlabs` or `whisper`) and what went wrong on the way. No words means local Whisper
/// times the song. `supported` is whether ComfyUI's timestamp node takes timed words (an older node pack does not).
async fn timed_words(state: &AppState, folder: &FsPath, session: &Obj, params: &Value, audio: &str, supported: bool) -> Result<(Vec<Value>, &'static str, Vec<String>), JobError> {
    const OLD_PACK: &str = "the node pack in ComfyUI is too old for timed words, update it and restart ComfyUI";
    if let Some(given) = params.get("words").filter(|v| !v.is_null()) {
        let words = clean_timed_words(given);
        if words.is_empty() {
            return Err(validation("words must be a list of {text, start, end} with times in seconds."));
        }
        if !supported {
            return Err(validation(format!("words cannot be used: {OLD_PACK}.")));
        }
        return Ok((words, "provided", Vec::new()));
    }
    let key = elevenlabs_key(state, session);
    if key.is_empty() || !flag(params, "use_elevenlabs", true) {
        return Ok((Vec::new(), "whisper", Vec::new()));
    }
    // The node is checked before Scribe is called, so no credits are spent on words that cannot be used.
    let heard = if supported { scribe_words(state, folder, &key, audio).await } else { Err(OLD_PACK.to_string()) };
    match heard {
        Ok(words) => Ok((words, "elevenlabs", Vec::new())),
        Err(message) => {
            let warning = format!("ElevenLabs was not used ({}). Timed with local Whisper instead.", message.trim_end_matches('.'));
            eprintln!("[VRGDG-RS API] {warning}");
            Ok((Vec::new(), "whisper", vec![warning]))
        }
    }
}

/// Write the heard words onto the existing scenes and turn the lyric lane on. Timing and media are not touched.
fn put_lyrics_on_scenes(folder: &FsPath, payload: &Obj, request: &Obj, replace_all: bool) -> std::io::Result<(usize, i64)> {
    let mut session = load_session(folder)?.session;
    let lyrics = text_or_empty(request.get("reference_lyrics"));
    let mut updated = 0;
    if let Some(scenes) = session.get_mut("segments").and_then(Value::as_array_mut) {
        let texts = lyrics_for_scenes(payload, scenes, &text_or_empty(request.get("instrumental_text")));
        for (scene, heard) in scenes.iter_mut().zip(texts) {
            let (Some(scene), Some(heard)) = (scene.as_object_mut(), heard) else { continue };
            let old = text_or_empty(scene.get("lyric_text")).trim().to_string();
            if !replace_all && !old.is_empty() {
                continue;
            }
            // Only an instrumental lyric sets "no lip sync" by itself. On any other scene someone chose it, so it stays.
            let chosen = scene.get("lyric_no_lip_sync").is_some_and(truthy) && !is_instrumental_lyric_text(&old);
            scene.insert("lyric_no_lip_sync".into(), json!(chosen || is_instrumental_lyric_text(&heard)));
            scene.insert("lyric_text".into(), json!(heard));
            updated += 1;
        }
        if !lyrics.is_empty() {
            apply_lyric_sections(scenes, &lyrics);
        }
    }
    if !lyrics.is_empty() {
        let mut mapper = Obj::new();
        mapper.insert("lines".into(), json!([]));
        if let Some(saved) = session.get("lyric_mapper").and_then(Value::as_object) {
            mapper.extend(saved.clone());
        }
        mapper.insert("source_text".into(), json!(lyrics));
        session.insert("lyric_mapper".into(), Value::Object(mapper));
    }
    session.insert("show_timeline_lyric_notes".into(), json!(true));
    Ok((updated, persist_session(folder, session, Stamp::now())?.revision))
}

/// Time the lyrics against the song, save the result and write the words onto the existing scenes. Returns the saved payload too.
async fn align(state: &AppState, ctx: &JobCtx, params: &Value) -> Result<(Value, Obj), JobError> {
    let (run, folder) = context_for(state, ctx).await?;
    let loaded = read_session(&folder).await?;
    let has_scenes = loaded.session.get("segments").and_then(Value::as_array).is_some_and(|a| a.iter().any(Value::is_object));
    let onto_scenes = flag(params, "apply_to_timeline", true) && has_scenes;
    let request = alignment_request(&loaded.session, &folder, params, onto_scenes)?;
    let known_nodes = &run.env.object_info;
    let supported = known_nodes.pointer("/VRGDG_TimestampedLyricsExtractor/input/optional/timed_words_json").is_some() && known_nodes.get("EmptyAudio").is_some();
    ctx.progress(ProgressUpdate { percent: 2.0, stage: "transcribing".into(), message: "Hearing the words...".into(), stage_count: 1, ..Default::default() });
    let audio = text_or_empty(request.get("audio_path"));
    let (words, source, warnings) = timed_words(state, &folder, &loaded.session, params, &audio, supported).await?;
    let mut workflow_request = request.clone();
    if let Some(last) = words.last().and_then(|w| w.get("end")).and_then(Value::as_f64) {
        let tools = state.builder_env().tools().map_err(validation)?;
        let song = audio.clone();
        let duration = tokio::task::spawn_blocking(move || h3_media::audio::probe_duration(&tools, &song).unwrap_or(0.0)).await.map_err(internal)?;
        workflow_request.insert("duration_seconds".into(), json!(duration.max(last)));
        workflow_request.insert("timed_words".into(), Value::Array(words));
    }
    ctx.progress(ProgressUpdate { percent: 5.0, stage: "building_workflow".into(), message: "Building the timestamp workflow...".into(), stage_count: 1, ..Default::default() });
    let graph = h3_graph::timestamp::timestamp_graph(&workflow_request).map_err(|e| validation(e.to_string()))?;
    if let Some(known) = run.env.object_info.as_object().filter(|m| !m.is_empty()) {
        let missing: Vec<&str> = ["VRGDG_TimestampedLyricsExtractor", "VRGDG_GetStems", "VRGDG_ShowText"].into_iter().filter(|c| !known.contains_key(*c)).collect();
        if !missing.is_empty() {
            return Err(fail(ApiError::new(axum::http::StatusCode::SERVICE_UNAVAILABLE, "COMFY_NODES_MISSING", format!("ComfyUI is missing these nodes: {}. Install or update the VRGDG node pack.", missing.join(", ")))));
        }
    }
    let graph = Value::Object(graph);
    // The progress socket is opened first, under the id the prompt is queued with, so no step is missed. Without it only the clock moves.
    let client_id = h3_comfy::unique_client_id();
    let feed = run.client.progress_feed(&client_id).await;
    let queued = run.client.queue_prompt_as(&graph, &client_id).await.map_err(|e| fail(ApiError::from(e)))?;
    ctx.set_prompt_id(&queued.prompt_id);
    ctx.progress(ProgressUpdate { percent: 15.0, stage: "aligning_lyrics".into(), message: "Timing the lyrics against the song...".into(), stage_count: 1, ..Default::default() });
    // 15% is the graph handed to ComfyUI and 70% the timing read back, so the work itself fills what lies between.
    let mut last_message = String::new();
    let history = run
        .client
        .wait_for_prompt_live(&queued.prompt_id, &graph, feed.as_ref(), Duration::from_secs(45 * 60), Duration::from_millis(500), &ctx.cancel, |live, elapsed| {
            let message = live.describe("Timing the lyrics against the song", elapsed);
            if message != last_message {
                ctx.progress(ProgressUpdate { percent: 15.0 + 55.0 * live.fraction, stage: "aligning_lyrics".into(), message: message.clone(), stage_count: 1, ..Default::default() });
                last_message = message;
            }
        })
        .await
        .map_err(|e| fail(ApiError::from(e)))?;
    drop(feed);
    let texts = h3_comfy::extract_texts(&history, &queued.prompt_id);
    let mut payload = parse_timestamped_lyrics_output(&texts.join("\n")).map_err(validation)?;
    payload.entry("segment_mode").or_insert_with(|| request["segment_mode"].clone());

    let path = payload_path(&folder);
    {
        let (path, value) = (path.clone(), Value::Object(payload.clone()));
        tokio::task::spawn_blocking(move || {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            atomic_write_json(&path, &value)
        })
        .await
        .map_err(internal)?
        .map_err(internal)?;
    }
    let mut applied: Option<(usize, i64)> = None;
    if onto_scenes {
        let _guard = state.edit_lock.lock().await;
        let (folder, payload, request) = (folder.clone(), payload.clone(), request.clone());
        let replace_all = flag(params, "replace_all", true);
        applied = Some(tokio::task::spawn_blocking(move || put_lyrics_on_scenes(&folder, &payload, &request, replace_all)).await.map_err(internal)?.map_err(internal)?);
    }
    let mut shown = request.clone();
    shown.shift_remove("reference_lyrics");
    shown.shift_remove("audio_path");
    let mut result = json!({
        "scenes_updated": applied.map_or(0, |a| a.0),
        "source": source,
        "warnings": warnings,
        "payload_path": path.display().to_string(),
        "lines": payload.get("segments").and_then(Value::as_array).map_or(0, Vec::len),
        "duration": payload.get("duration").cloned().unwrap_or(Value::Null),
        "segment_mode": payload.get("segment_mode").cloned().unwrap_or(Value::Null),
        "request": shown,
    });
    if let Some((_, revision)) = applied {
        result["revision"] = json!(revision);
    }
    Ok((result, payload))
}

async fn align_job(state: Arc<AppState>, ctx: JobCtx) -> Result<Value, JobError> {
    Ok(align(&state, &ctx, &ctx.params.clone()).await?.0)
}

fn has_scene_media(segment: &Value) -> bool {
    ["approved_image_path", "custom_image_path", "video_path", "rendered_video_path"].iter().any(|k| !text_or_empty(segment.get(*k)).trim().is_empty())
        || segment.get("image_history").is_some_and(truthy)
        || segment.get("video_history").is_some_and(truthy)
}

/// Create the project's scenes from timed lyric lines, timing the song first unless a saved result is reused.
async fn from_lines_job(state: Arc<AppState>, ctx: JobCtx) -> Result<Value, JobError> {
    let params = ctx.params.clone();
    let pid = ctx.project_id.clone().ok_or_else(|| validation("project_id is required."))?;
    let folder = resolve_project(&state.roots(), &pid).map_err(fail)?;
    let loaded = read_session(&folder).await?;
    let existing: Vec<&Value> = loaded.session.get("segments").and_then(Value::as_array).map(|a| a.iter().filter(|s| s.is_object()).collect()).unwrap_or_default();
    if !existing.is_empty() && !flag(&params, "replace_existing", false) {
        return Err(validation(format!("The project already has {} scenes. Pass replace_existing=true to rebuild them from the lyrics.", existing.len())));
    }
    if existing.iter().any(|s| has_scene_media(s)) {
        return Err(validation("Some scenes already have images or videos. Delete those first; rebuilding would orphan them."));
    }
    let request = alignment_request(&loaded.session, &folder, &params, false)?;
    let saved = payload_path(&folder);
    let (mut source, mut warnings) = (json!("saved"), json!([]));
    let payload: Obj = if flag(&params, "use_saved_alignment", false) && saved.is_file() {
        ctx.progress(ProgressUpdate { percent: 50.0, stage: "using_saved_alignment".into(), message: "Using the saved lyric timing...".into(), stage_count: 1, ..Default::default() });
        let text = std::fs::read_to_string(&saved).map_err(internal)?;
        serde_json::from_str::<Obj>(&text).map_err(internal)?
    } else {
        let mut only_time = params.clone();
        if let Some(map) = only_time.as_object_mut() {
            map.insert("apply_to_timeline".into(), json!(false));
        }
        let (aligned, payload) = align(&state, &ctx, &only_time).await?;
        (source, warnings) = (aligned["source"].clone(), aligned["warnings"].clone());
        payload
    };
    if ctx.is_cancelled() {
        return Err(JobError::cancelled());
    }
    ctx.progress(ProgressUpdate { percent: 80.0, stage: "creating_scenes".into(), message: "Creating timeline scenes...".into(), stage_count: 1, ..Default::default() });

    let mode = text_or_empty(request.get("segment_mode"));
    let enforce = flag(&params, "enforce_lengths", true);
    let build = BuildParams {
        segment_mode: mode.clone(),
        instrumental_text: text_or_empty(request.get("instrumental_text")),
        min_scene_seconds: request["min_scene_seconds"].as_f64().unwrap_or(1.0),
        max_scene_seconds: request["max_scene_seconds"].as_f64().unwrap_or(8.0),
        min_gap_seconds: request["min_gap_seconds"].as_f64().unwrap_or(2.0),
        include_instrumental_gaps: request["include_instrumental_gaps"].as_bool().unwrap_or(true),
        enforce_lengths: enforce,
    };
    let lyrics = text_or_empty(request.get("reference_lyrics"));
    let scenes = {
        let lyrics = lyrics.clone();
        tokio::task::spawn_blocking(move || build_scenes_from_payload(&payload.clone(), &build, &lyrics, &mut new_scene_id).map(|s| (s, payload)))
            .await
            .map_err(internal)?
            .map_err(validation)?
    };
    let (scenes, payload) = scenes;

    let revision = {
        let _guard = state.edit_lock.lock().await;
        let folder = folder.clone();
        let scenes = scenes.clone();
        let duration = payload.get("duration").and_then(Value::as_f64).unwrap_or(0.0);
        tokio::task::spawn_blocking(move || -> std::io::Result<i64> {
            let mut session = load_session(&folder)?.session;
            session.insert("segments".into(), Value::Array(scenes));
            session.insert("overlay_segments".into(), json!([]));
            session.insert("lyric_mapper".into(), json!({"source_text": lyrics, "lines": []}));
            // The Video Builder turns the lyric lane on once lyrics are placed on the timeline.
            session.insert("show_timeline_lyric_notes".into(), json!(true));
            if duration > 0.0 {
                let current = session.get("audio_duration").filter(|v| truthy(v)).and_then(Value::as_f64).unwrap_or(0.0);
                session.insert("audio_duration".into(), json!(current.max(duration)));
            }
            Ok(persist_session(&folder, session, Stamp::now())?.revision)
        })
        .await
        .map_err(internal)?
        .map_err(internal)?
    };

    let lengths: Vec<f64> = scenes.iter().map(|s| round_to(s["end"].as_f64().unwrap_or(0.0) - s["start"].as_f64().unwrap_or(0.0), 2)).collect();
    let shortest = lengths.iter().copied().fold(f64::INFINITY, f64::min);
    let longest = lengths.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    ctx.progress(ProgressUpdate { percent: 100.0, stage: "completed".into(), message: format!("Created {} scenes.", scenes.len()), stage_count: 1, ..Default::default() });
    Ok(json!({
        "scenes": scenes.len(),
        "shortest_seconds": shortest,
        "longest_seconds": longest,
        "segment_mode": mode,
        "preserved_reference_units": REFERENCE_UNIT_MODES.contains(&mode.as_str()) && !enforce,
        "source": source,
        "warnings": warnings,
        "revision": revision,
    }))
}
