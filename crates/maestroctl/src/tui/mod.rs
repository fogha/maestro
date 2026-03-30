mod client;
pub mod state;
mod ui;

use crossterm::{
    event::{self, Event, KeyCode, KeyEvent, KeyModifiers},
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use ratatui::{Terminal, backend::CrosstermBackend};
use std::io;
use std::time::Duration;
use tokio::sync::mpsc;

// ── Poll data ────────────────────────────────────────────────────────────

/// All data fetched in one background poll cycle.  Returned via an mpsc channel
/// so the HTTP work never blocks the keyboard-input arm of the event loop.
struct PollData {
    status: Result<state::DaemonStatus, String>,
    models: Result<Vec<state::ModelEntry>, String>,
    models_detail: Result<Vec<state::ModelDetailEntry>, String>,
    traces: Result<Vec<state::TraceEntry>, String>,
    metrics: Result<state::MetricsSnapshot, String>,
}

/// Fetch all status data concurrently (tokio::join!), then send the result
/// back on `tx`.  Intended to be spawned with `tokio::spawn` so it never
/// blocks the main event loop.
async fn poll_background(
    http: reqwest::Client,
    base_url: String,
    tx: mpsc::UnboundedSender<PollData>,
) {
    // All five requests run in parallel.
    let (status, models, models_detail, traces, metrics) = tokio::join!(
        client::fetch_status(&http, &base_url),
        client::fetch_models(&http, &base_url),
        client::fetch_models_detail(&http, &base_url),
        client::fetch_traces(&http, &base_url),
        client::fetch_metrics(&http, &base_url),
    );
    let _ = tx.send(PollData {
        status,
        models,
        models_detail,
        traces,
        metrics,
    });
}

/// Apply a completed `PollData` batch to the app state.
fn apply_poll(app: &mut App, data: PollData) {
    match data.status {
        Ok(s) => {
            App::push_sample(&mut app.mem_history, s.pressure.mem_available_mb);
            App::push_sample(&mut app.swap_history, s.pressure.swap_used_mb);
            app.status = Some(s);
            app.status_error = None;
        }
        Err(e) => {
            app.status_error = Some(e);
        }
    }
    if let Ok(models) = data.models {
        app.models = models;
    }
    if let Ok(detail) = data.models_detail {
        // Clamp cursor to valid range when model list changes.
        if !detail.is_empty() && app.models_detail_cursor >= detail.len() {
            app.models_detail_cursor = detail.len() - 1;
        }
        app.models_detail = detail;
    }
    if let Ok(traces) = data.traces {
        app.recent_traces = traces;
    }
    if let Ok(snap) = data.metrics {
        let req_delta = snap.requests_total.saturating_sub(app.prev_requests_total);
        let tok_delta = snap.tokens_out_total.saturating_sub(app.prev_tokens_total);
        let tps = tok_delta / 3;
        app.prev_requests_total = snap.requests_total;
        app.prev_tokens_total = snap.tokens_out_total;
        App::push_sample(&mut app.requests_history, req_delta);
        App::push_sample(&mut app.tokens_history, tok_delta);
        App::push_sample(&mut app.tps_history, tps);
        app.metrics_snapshot = Some(snap);
    }
}

use state::{AUTO_MODEL, App, ChatBubble, InputMode, Role, ViewMode};

pub async fn run(base_url: String) -> io::Result<()> {
    run_with_mode(base_url, ViewMode::Chat).await
}

pub async fn run_dashboard(base_url: String) -> io::Result<()> {
    run_with_mode(base_url, ViewMode::Dashboard).await
}

async fn run_with_mode(base_url: String, mode: ViewMode) -> io::Result<()> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let result = run_app(&mut terminal, base_url, mode).await;

    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
    terminal.show_cursor()?;

    result
}

async fn run_app(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    base_url: String,
    initial_mode: ViewMode,
) -> io::Result<()> {
    let mut app = App::new(base_url, initial_mode);
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .expect("failed to build HTTP client");

    let chat_http = reqwest::Client::builder()
        .timeout(Duration::from_secs(300))
        .build()
        .expect("failed to build chat HTTP client");

    let (chat_tx, mut chat_rx) = mpsc::unbounded_channel::<client::ChatEvent>();
    let (poll_data_tx, mut poll_data_rx) = mpsc::unbounded_channel::<PollData>();

    // Kick off the first poll immediately in the background so the UI
    // isn't blank while we wait for the first 3-second tick.
    tokio::spawn(poll_background(
        http.clone(),
        app.base_url.clone(),
        poll_data_tx.clone(),
    ));

    let mut poll_ticker = tokio::time::interval(Duration::from_secs(3));
    poll_ticker.tick().await; // consume the immediate first tick
    // one poll is already in-flight; track so we don't pile up concurrent ones
    let mut poll_in_flight = true;

    loop {
        terminal.draw(|f| ui::draw(f, &app))?;

        // Drain all pending chat-stream events (non-blocking).
        while let Ok(ev) = chat_rx.try_recv() {
            handle_chat_event(&mut app, ev);
        }

        // Apply any completed poll results (non-blocking).
        while let Ok(data) = poll_data_rx.try_recv() {
            apply_poll(&mut app, data);
            poll_in_flight = false;
        }

        tokio::select! {
            // Every 3 s: spawn a new background poll (skip if one is still in
            // flight to prevent piling up when maestrod is under load).
            _ = poll_ticker.tick() => {
                if !poll_in_flight {
                    poll_in_flight = true;
                    tokio::spawn(poll_background(
                        http.clone(),
                        app.base_url.clone(),
                        poll_data_tx.clone(),
                    ));
                }
            }

            // Every 16 ms (~60 fps): drain ALL pending keyboard events so
            // the input buffer never falls more than one frame behind.
            // This arm is NEVER blocked by HTTP polling.
            _ = tokio::time::sleep(Duration::from_millis(16)) => {
                while event::poll(Duration::from_millis(0))? {
                    if let Event::Key(key) = event::read()?
                        && key.kind == crossterm::event::KeyEventKind::Press
                    {
                        handle_key(&mut app, key, &chat_http, &chat_tx).await;
                    }
                }
            }
        }

        if app.should_quit {
            return Ok(());
        }
    }
}

fn handle_chat_event(app: &mut App, ev: client::ChatEvent) {
    match ev {
        // Each token carries its stream_key so concurrent streams never mix.
        client::ChatEvent::Token(key, content) => {
            // Ignore tokens for streams the user has explicitly cancelled (key
            // removed from streaming_models via Esc).
            if !app.streaming_models.contains(key.as_str()) {
                return;
            }
            let history = app.chats.entry(key.clone()).or_default();
            if let Some(last) = history
                .last_mut()
                .filter(|b| matches!(b.role, Role::Assistant))
            {
                last.content.push_str(&content);
            } else {
                history.push(ChatBubble {
                    role: Role::Assistant,
                    content,
                    meta: None,
                    responder_model: None,
                });
            }
            // Auto-scroll only if the user is currently watching this stream.
            if app.current_model() == key && app.chat_pinned_to_bottom {
                app.chat_scroll = 0;
            }
        }
        client::ChatEvent::Meta(key, meta) => {
            let history = app.chats.entry(key).or_default();
            if let Some(last) = history
                .last_mut()
                .filter(|b| matches!(b.role, Role::Assistant))
            {
                if last.responder_model.is_none() {
                    last.responder_model = meta.model.clone();
                }
                last.meta = Some(meta);
            }
        }
        client::ChatEvent::Error(key, e) => {
            let history = app.chats.entry(key.clone()).or_default();
            history.push(ChatBubble {
                role: Role::System,
                content: format!("error: {e}"),
                meta: None,
                responder_model: None,
            });
            app.streaming_models.remove(&key);
        }
        client::ChatEvent::Done(key) => {
            app.streaming_models.remove(&key);
        }
        client::ChatEvent::SimulationUpdate(delta) => {
            if delta > 0 {
                app.active_simulations += delta as usize;
            } else {
                app.active_simulations = app
                    .active_simulations
                    .saturating_sub(delta.unsigned_abs() as usize);
            }
        }
    }
}

async fn handle_key(
    app: &mut App,
    key: KeyEvent,
    chat_http: &reqwest::Client,
    chat_tx: &mpsc::UnboundedSender<client::ChatEvent>,
) {
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
        app.should_quit = true;
        return;
    }

    // ── Global tab switching ─────────────────────────────────────────────
    // Ctrl+D / F2     → toggle Dashboard ↔ Chat
    // Ctrl+O / F3     → Models tab (from any view)
    // Esc (in Models) → back to Chat
    let toggle_dashboard = (key.modifiers.contains(KeyModifiers::CONTROL)
        && key.code == KeyCode::Char('d'))
        || key.code == KeyCode::Char('\x04')
        || key.code == KeyCode::F(2);
    if toggle_dashboard {
        app.view_mode = match app.view_mode {
            ViewMode::Chat | ViewMode::Models => ViewMode::Dashboard,
            ViewMode::Dashboard => ViewMode::Chat,
        };
        return;
    }

    // Ctrl+O / F3 → toggle Models tab from any view.
    let open_models = key.code == KeyCode::F(3)
        || (key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('o'));
    if open_models {
        app.view_mode = match app.view_mode {
            ViewMode::Models => ViewMode::Chat,
            _ => ViewMode::Models,
        };
        return;
    }

    // ── Models tab navigation ────────────────────────────────────────────
    if app.view_mode == ViewMode::Models {
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                app.models_detail_cursor = app.models_detail_cursor.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if !app.models_detail.is_empty() {
                    app.models_detail_cursor =
                        (app.models_detail_cursor + 1).min(app.models_detail.len() - 1);
                }
            }
            KeyCode::Esc | KeyCode::Char('q') => {
                app.view_mode = ViewMode::Chat;
            }
            _ => {}
        }
        return;
    }

    match app.view_mode {
        ViewMode::Dashboard => {
            if key.code == KeyCode::Char('a') || key.code == KeyCode::Char('A') {
                let client = chat_http.clone();
                let base = app.base_url.clone();
                let tx = chat_tx.clone();
                tokio::spawn(async move {
                    let _ = tx.send(client::ChatEvent::SimulationUpdate(1));
                    let messages = vec![serde_json::json!({
                        "role": "user",
                        "content": "Write a python script to calculate the fibonacci sequence. Just output the code, no explanation."
                    })];
                    // We just fire a request and ignore the stream output, but we need a dummy channel
                    // to consume the stream so it actually runs to completion.
                    let (dummy_tx, mut dummy_rx) = mpsc::unbounded_channel();

                    // Fire the request (simulation key is ephemeral, dummy_tx is discarded)
                    tokio::spawn(async move {
                        client::stream_chat(
                            &client,
                            &base,
                            "auto",
                            messages,
                            dummy_tx,
                            "simulation".to_string(),
                        )
                        .await;
                    });

                    // Drain the dummy stream until done
                    while let Some(ev) = dummy_rx.recv().await {
                        if matches!(
                            ev,
                            client::ChatEvent::Done(_) | client::ChatEvent::Error(_, _)
                        ) {
                            break;
                        }
                    }

                    let _ = tx.send(client::ChatEvent::SimulationUpdate(-1));
                });
            }
        }
        ViewMode::Chat => match app.input_mode {
            InputMode::PullModel => handle_pull_input(app, key, chat_http),
            InputMode::Chat => handle_chat_input(app, key, chat_http, chat_tx).await,
        },
        // Models view navigation is handled in the early-return block above.
        ViewMode::Models => {}
    }
}

fn handle_pull_input(app: &mut App, key: KeyEvent, http: &reqwest::Client) {
    match key.code {
        KeyCode::Esc => {
            app.input_mode = InputMode::Chat;
            app.pull_input.clear();
            app.model_op_status = None;
        }
        KeyCode::Enter => {
            if app.pull_input.trim().is_empty() {
                return;
            }
            let model = app.pull_input.trim().to_string();
            app.pull_input.clear();
            app.input_mode = InputMode::Chat;
            app.model_op_status = Some(format!("pulling {model}..."));

            let client = http.clone();
            let base = app.base_url.clone();

            tokio::spawn(async move {
                // Fire and forget — the next poll will pick up the new model
                let _ = client::pull_model(&client, &base, &model).await;
            });
        }
        KeyCode::Backspace => {
            app.pull_input.pop();
        }
        KeyCode::Char(c) => {
            app.pull_input.push(c);
        }
        _ => {}
    }
}

async fn handle_chat_input(
    app: &mut App,
    key: KeyEvent,
    chat_http: &reqwest::Client,
    chat_tx: &mpsc::UnboundedSender<client::ChatEvent>,
) {
    match key.code {
        KeyCode::Esc => {
            let key = app.chat_key();
            if app.streaming_models.contains(key.as_str()) {
                // UI-level cancel: stop showing tokens for this model.
                // The HTTP connection drains in the background and Maestro
                // will see the client disconnect and cancel the request.
                app.streaming_models.remove(&key);
                app.chat_history_mut().push(ChatBubble {
                    role: Role::System,
                    content: "(cancelled)".to_string(),
                    meta: None,
                    responder_model: None,
                });
            }
        }
        KeyCode::Tab => {
            // Always allow switching — ongoing streams continue in the background
            app.cycle_model();
            app.chat_scroll = 0;
            app.chat_pinned_to_bottom = true;
            app.model_op_status = None;
        }
        KeyCode::Enter => {
            if app.input.trim().is_empty() {
                return;
            }

            let key = app.chat_key();

            // Only block if THIS specific model is already streaming.
            // Sending to a different model is always allowed — Maestro will
            // queue the request and process it when resources are available.
            if app.streaming_models.contains(key.as_str()) {
                app.model_op_status = Some("generating… press Esc to cancel".to_string());
                return;
            }

            let user_msg = app.input.trim().to_string();
            app.input.clear();
            app.model_op_status = None;

            app.chat_history_mut().push(ChatBubble {
                role: Role::User,
                content: user_msg.clone(),
                meta: None,
                responder_model: None,
            });

            app.streaming_models.insert(key.clone());
            app.chat_scroll = 0;
            app.chat_pinned_to_bottom = true;

            let messages: Vec<serde_json::Value> = app
                .chat_history()
                .iter()
                .filter(|b| matches!(b.role, Role::User | Role::Assistant))
                .map(|b| {
                    let role = match b.role {
                        Role::User => "user",
                        Role::Assistant => "assistant",
                        Role::System => "system",
                    };
                    serde_json::json!({"role": role, "content": b.content})
                })
                .collect();

            let client = chat_http.clone();
            let base = app.base_url.clone();
            let model = app.current_model().to_string();
            let tx = chat_tx.clone();

            tokio::spawn(async move {
                client::stream_chat(&client, &base, &model, messages, tx, key).await;
            });
        }
        KeyCode::Backspace => {
            app.input.pop();
        }
        KeyCode::Char(c) if key.modifiers.contains(KeyModifiers::CONTROL) => match c {
            'p' => {
                app.input_mode = InputMode::PullModel;
                app.pull_input.clear();
                app.model_op_status = None;
            }
            'l' => {
                let model = app.current_model().to_string();
                if model == AUTO_MODEL {
                    app.model_op_status =
                        Some("cannot load 'auto' — select a specific model".to_string());
                } else {
                    app.model_op_status = Some(format!("loading {model}..."));
                    let client = chat_http.clone();
                    let base = app.base_url.clone();
                    tokio::spawn(async move {
                        let _ = client::load_model(&client, &base, &model).await;
                    });
                }
            }
            'u' => {
                let model = app.current_model().to_string();
                if model == AUTO_MODEL {
                    app.model_op_status =
                        Some("cannot unload 'auto' — select a specific model".to_string());
                } else {
                    app.model_op_status = Some(format!("unloading {model}..."));
                    let client = chat_http.clone();
                    let base = app.base_url.clone();
                    tokio::spawn(async move {
                        let _ = client::unload_model(&client, &base, &model).await;
                    });
                }
            }
            _ => {}
        },
        KeyCode::Up => {
            app.chat_scroll = app.chat_scroll.saturating_add(3);
            app.chat_pinned_to_bottom = false;
        }
        KeyCode::Down => {
            app.chat_scroll = app.chat_scroll.saturating_sub(3);
            if app.chat_scroll == 0 {
                app.chat_pinned_to_bottom = true;
            }
        }
        KeyCode::PageUp => {
            app.chat_scroll = app.chat_scroll.saturating_add(20);
            app.chat_pinned_to_bottom = false;
        }
        KeyCode::PageDown => {
            app.chat_scroll = app.chat_scroll.saturating_sub(20);
            if app.chat_scroll == 0 {
                app.chat_pinned_to_bottom = true;
            }
        }
        KeyCode::End => {
            app.chat_scroll = 0;
            app.chat_pinned_to_bottom = true;
        }
        KeyCode::Char(c) => {
            // Allow typing freely — even while other models are generating.
            // Only suppress input if the CURRENT model is actively streaming.
            if !app.current_model_is_streaming() {
                app.input.push(c);
            }
        }
        _ => {}
    }
}
