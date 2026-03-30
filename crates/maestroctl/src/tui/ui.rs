use ratatui::{
    Frame,
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Cell, Gauge, Paragraph, Row, Sparkline, Table, Wrap},
};

use super::state::{AUTO_MODEL, App, InputMode, Panel, Role, ViewMode};

pub fn draw(f: &mut Frame, app: &App) {
    match app.view_mode {
        ViewMode::Chat => draw_chat_view(f, app),
        ViewMode::Dashboard => draw_dashboard_view(f, app),
        ViewMode::Models => draw_models_view(f, app),
    }
}

fn draw_chat_view(f: &mut Frame, app: &App) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(8),
            Constraint::Length(3),
            Constraint::Length(1),
        ])
        .split(f.area());

    draw_status_bar(f, app, chunks[0]);
    draw_main_area(f, app, chunks[1]);
    draw_input_bar(f, app, chunks[2]);
    draw_help_bar(f, app, chunks[3]);
}

// ── Dashboard view ──────────────────────────────────────────────────

fn draw_dashboard_view(f: &mut Frame, app: &App) {
    let outer = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3), // header
            Constraint::Min(10),   // body
            Constraint::Length(1), // help bar
        ])
        .split(f.area());

    draw_dashboard_header(f, app, outer[0]);
    draw_dashboard_body(f, app, outer[1]);
    draw_dashboard_help(f, app, outer[2]);
}

fn draw_dashboard_header(f: &mut Frame, app: &App, area: Rect) {
    let spans = match &app.status {
        Some(s) => {
            let p_color = pressure_color(&s.pressure.level);
            let mut v = vec![
                Span::styled(
                    "  MAESTRO DASHBOARD  ",
                    Style::default()
                        .fg(Color::Black)
                        .bg(Color::Magenta)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw("  "),
                Span::styled(&s.status, Style::default().fg(Color::Green)),
                sep(),
                Span::styled(
                    format!("pressure: {}", s.pressure.level),
                    Style::default().fg(p_color),
                ),
                sep(),
                Span::raw(format!(
                    "mem: {}/{}MB",
                    s.pressure.mem_available_mb, s.pressure.mem_total_mb
                )),
                sep(),
                Span::raw(format!("swap: {}MB", s.pressure.swap_used_mb)),
            ];
            if let Some(gpu) = s.pressure.gpu_available_mb {
                v.push(sep());
                v.push(Span::raw(format!("gpu: {gpu}MB")));
            }
            if let Some(ref m) = app.metrics_snapshot {
                let tps = app.tps_history.back().copied().unwrap_or(0);
                v.push(sep());
                v.push(Span::styled(
                    format!("TPS: {tps}"),
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD),
                ));
                v.push(sep());
                v.push(Span::styled(
                    format!("reqs: {}", m.requests_total),
                    Style::default().fg(Color::White),
                ));
                v.push(sep());
                let err_color = if m.errors_total > 0 {
                    Color::Red
                } else {
                    Color::Green
                };
                v.push(Span::styled(
                    format!("errs: {}", m.errors_total),
                    Style::default().fg(err_color),
                ));
            }
            if app.active_simulations > 0 {
                v.push(sep());
                v.push(Span::styled(
                    format!("simulated agents: {}", app.active_simulations),
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::SLOW_BLINK),
                ));
            }
            v
        }
        None => {
            let msg = match &app.status_error {
                Some(e) => format!("  MAESTRO DASHBOARD  │  disconnected: {e}"),
                None => "  MAESTRO DASHBOARD  │  connecting...".to_string(),
            };
            vec![Span::raw(msg)]
        }
    };

    let block = Block::default()
        .borders(Borders::BOTTOM)
        .border_style(Style::default().fg(Color::Magenta));
    let paragraph = Paragraph::new(Line::from(spans)).block(block);
    f.render_widget(paragraph, area);
}

fn draw_dashboard_body(f: &mut Frame, app: &App, area: Rect) {
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(11), // top row: memory + scheduler + throughput
            Constraint::Length(10), // live requests
            Constraint::Min(7),     // bottom row: models + latency
        ])
        .split(area);

    // Top row: 3 columns
    let top = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage(33),
            Constraint::Percentage(34),
            Constraint::Percentage(33),
        ])
        .split(rows[0]);

    draw_memory_panel(f, app, top[0]);
    draw_scheduler_dashboard(f, app, top[1]);
    draw_throughput_panel(f, app, top[2]);

    // Full-width live requests table
    draw_live_requests(f, app, rows[1]);

    // Bottom row: models + latency
    let bottom = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(45), Constraint::Percentage(55)])
        .split(rows[2]);

    draw_models_table(f, app, bottom[0]);
    draw_latency_panel(f, app, bottom[1]);
}

fn draw_memory_panel(f: &mut Frame, app: &App, area: Rect) {
    let block = Block::default()
        .title(" Memory & Pressure ")
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::DarkGray));

    let inner = block.inner(area);
    f.render_widget(block, area);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1), // label
            Constraint::Length(2), // mem sparkline
            Constraint::Length(1), // label
            Constraint::Length(2), // swap sparkline
            Constraint::Min(1),    // gauge
        ])
        .split(inner);

    // Memory available sparkline
    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled("  Memory available ", Style::default().fg(Color::Cyan)),
            Span::styled(
                "(MB, last 60 samples)",
                Style::default().fg(Color::DarkGray),
            ),
        ])),
        chunks[0],
    );

    let mem_data: Vec<u64> = app.mem_history.iter().copied().collect();
    let mem_spark = Sparkline::default()
        .data(&mem_data)
        .style(Style::default().fg(Color::Cyan));
    f.render_widget(mem_spark, chunks[1]);

    // Swap sparkline
    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled("  Swap used ", Style::default().fg(Color::Yellow)),
            Span::styled("(MB)", Style::default().fg(Color::DarkGray)),
        ])),
        chunks[2],
    );

    let swap_data: Vec<u64> = app.swap_history.iter().copied().collect();
    let swap_spark = Sparkline::default()
        .data(&swap_data)
        .style(Style::default().fg(Color::Yellow));
    f.render_widget(swap_spark, chunks[3]);

    // Memory utilization gauge
    if let Some(ref s) = app.status {
        let total = s.pressure.mem_total_mb;
        if total > 0 {
            let used = total.saturating_sub(s.pressure.mem_available_mb);
            let pct = (used as f64 / total as f64).min(1.0);
            let gauge_color = if pct > 0.85 {
                Color::Red
            } else if pct > 0.65 {
                Color::Yellow
            } else {
                Color::Green
            };
            let gauge = Gauge::default()
                .gauge_style(Style::default().fg(gauge_color))
                .ratio(pct)
                .label(format!("{:.0}% used ({used}/{total}MB)", pct * 100.0));
            f.render_widget(gauge, chunks[4]);
        }
    }
}

fn draw_models_table(f: &mut Frame, app: &App, area: Rect) {
    let block = Block::default()
        .title(" Models ")
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::DarkGray));

    let inner = block.inner(area);
    f.render_widget(block, area);

    let mut lines: Vec<Line> = Vec::new();

    // Header row
    lines.push(Line::from(vec![Span::styled(
        format!(
            "  {:<24} {:<8} {:>7} {:>7} {:>4}",
            "MODEL", "STATE", "SIZE", "IDLE", "ACT"
        ),
        Style::default()
            .fg(Color::White)
            .add_modifier(Modifier::BOLD),
    )]));
    lines.push(Line::from(Span::styled(
        format!("  {}", "─".repeat(56)),
        Style::default().fg(Color::DarkGray),
    )));

    if let Some(ref status) = app.status {
        for model in &status.models.resident {
            let state_color = match model.state.as_str() {
                "hot" => Color::Green,
                "warming" => Color::Yellow,
                "cooling" => Color::Blue,
                _ => Color::DarkGray,
            };
            let size_mb = model.size_bytes.unwrap_or(0) / (1024 * 1024);
            let idle_str = match model.idle_secs {
                Some(s) if s > 0 => format!("{s}s"),
                _ => "-".to_string(),
            };
            let name_display = if model.name.len() > 24 {
                format!("{}…", &model.name[..23])
            } else {
                model.name.clone()
            };

            lines.push(Line::from(vec![
                Span::raw("  "),
                Span::styled(
                    format!("{:<24} ", name_display),
                    Style::default().fg(Color::White),
                ),
                Span::styled(
                    format!("{:<8} ", model.state),
                    Style::default().fg(state_color),
                ),
                Span::styled(
                    format!("{:>5}MB ", size_mb),
                    Style::default().fg(Color::DarkGray),
                ),
                Span::styled(
                    format!("{:>6} ", idle_str),
                    Style::default().fg(Color::DarkGray),
                ),
                Span::styled(
                    format!("{:>4}", model.active_requests),
                    Style::default().fg(if model.active_requests > 0 {
                        Color::Yellow
                    } else {
                        Color::DarkGray
                    }),
                ),
            ]));
        }

        // Show cold (unloaded) models from the model list
        for m in &app.models {
            let already_shown = status.models.resident.iter().any(|r| r.name == m.id);
            if !already_shown {
                let name_display = if m.id.len() > 24 {
                    format!("{}…", &m.id[..23])
                } else {
                    m.id.clone()
                };
                lines.push(Line::from(vec![
                    Span::raw("  "),
                    Span::styled(
                        format!("{:<24} ", name_display),
                        Style::default().fg(Color::DarkGray),
                    ),
                    Span::styled("cold     ", Style::default().fg(Color::DarkGray)),
                    Span::styled("     -  ", Style::default().fg(Color::DarkGray)),
                    Span::styled("     -  ", Style::default().fg(Color::DarkGray)),
                    Span::styled("   -", Style::default().fg(Color::DarkGray)),
                ]));
            }
        }
    }

    if lines.len() <= 2 {
        lines.push(Line::from(Span::styled(
            "  (no models)",
            Style::default().fg(Color::DarkGray),
        )));
    }

    let paragraph = Paragraph::new(lines).wrap(Wrap { trim: false });
    f.render_widget(paragraph, inner);
}

fn draw_scheduler_dashboard(f: &mut Frame, app: &App, area: Rect) {
    let block = Block::default()
        .title(" Scheduler & Engines ")
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::DarkGray));

    let inner = block.inner(area);
    f.render_widget(block, area);

    if let Some(ref s) = app.status {
        let max_active = s.scheduler.max_active_streams.max(1);
        let max_queue = s.scheduler.max_queue.max(1);

        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(2), // active gauge
                Constraint::Length(2), // queue gauge
                Constraint::Min(0),    // engines + mode
            ])
            .split(inner);

        // Active streams gauge
        let active_ratio = (s.scheduler.active as f64 / max_active as f64).min(1.0);
        let active_color = if active_ratio > 0.8 {
            Color::Red
        } else if active_ratio > 0.5 {
            Color::Yellow
        } else {
            Color::Green
        };
        let active_gauge = Gauge::default()
            .block(Block::default().title(Span::styled(
                format!("Active {}/{}", s.scheduler.active, max_active),
                Style::default().fg(Color::White),
            )))
            .gauge_style(Style::default().fg(active_color))
            .ratio(active_ratio);
        f.render_widget(active_gauge, chunks[0]);

        // Queue depth gauge
        let queue_ratio = (s.scheduler.queue_depth as f64 / max_queue as f64).min(1.0);
        let queue_color = if queue_ratio > 0.8 {
            Color::Red
        } else if queue_ratio > 0.5 {
            Color::Yellow
        } else {
            Color::Green
        };
        let queue_gauge = Gauge::default()
            .block(Block::default().title(Span::styled(
                format!("Queued {}/{}", s.scheduler.queue_depth, max_queue),
                Style::default().fg(Color::White),
            )))
            .gauge_style(Style::default().fg(queue_color))
            .ratio(queue_ratio);
        f.render_widget(queue_gauge, chunks[1]);

        // Engine list + mode summary
        let mut info_lines = Vec::new();
        let mode_color = pressure_color(&s.mode);
        info_lines.push(Line::from(vec![
            Span::raw("  mode: "),
            Span::styled(
                &s.mode,
                Style::default().fg(mode_color).add_modifier(Modifier::BOLD),
            ),
            Span::raw(format!(
                "  {} hot  {}MB",
                s.models.hot_count, s.models.resident_size_mb
            )),
        ]));

        for engine in &s.engines {
            let marker = if engine.default { "★ " } else { "  " };
            let color = if engine.default {
                Color::Cyan
            } else {
                Color::White
            };
            info_lines.push(Line::from(vec![
                Span::styled(marker, Style::default().fg(Color::Yellow)),
                Span::styled(&engine.name, Style::default().fg(color)),
                if engine.default {
                    Span::styled(" (default)", Style::default().fg(Color::DarkGray))
                } else {
                    Span::raw("")
                },
            ]));
        }
        f.render_widget(Paragraph::new(info_lines), chunks[2]);
    } else {
        f.render_widget(
            Paragraph::new(Span::styled(
                "  (no data)",
                Style::default().fg(Color::DarkGray),
            )),
            inner,
        );
    }
}

fn draw_throughput_panel(f: &mut Frame, app: &App, area: Rect) {
    let block = Block::default()
        .title(" Throughput ")
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::DarkGray));

    let inner = block.inner(area);
    f.render_widget(block, area);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Length(2),
            Constraint::Length(1),
            Constraint::Min(1),
        ])
        .split(inner);

    // Requests sparkline
    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled("  Requests ", Style::default().fg(Color::Green)),
            Span::styled("(per 3s)", Style::default().fg(Color::DarkGray)),
        ])),
        chunks[0],
    );

    let req_data: Vec<u64> = app.requests_history.iter().copied().collect();
    let req_spark = Sparkline::default()
        .data(&req_data)
        .style(Style::default().fg(Color::Green));
    f.render_widget(req_spark, chunks[1]);

    // TPS sparkline
    let current_tps = app.tps_history.back().copied().unwrap_or(0);
    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled("  Tokens Per Second ", Style::default().fg(Color::Cyan)),
            Span::styled(
                format!("(current: {current_tps})"),
                Style::default().fg(Color::DarkGray),
            ),
        ])),
        chunks[2],
    );

    let tps_data: Vec<u64> = app.tps_history.iter().copied().collect();
    let tps_spark = Sparkline::default()
        .data(&tps_data)
        .style(Style::default().fg(Color::Cyan));
    f.render_widget(tps_spark, chunks[3]);
}

/// Truncate a string to `max` chars, appending `…` if it was cut.
fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let cut: String = s.chars().take(max.saturating_sub(1)).collect();
        format!("{cut}…")
    }
}

fn draw_live_requests(f: &mut Frame, app: &App, area: Rect) {
    let block = Block::default()
        .title(" Live Requests — agent activity through Maestro (newest first) ")
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Cyan));

    // Column widths — MODEL is flexible (fills remaining space), everything
    // else is fixed so nothing shifts when a long model name appears.
    let widths = [
        Constraint::Length(9),  // ID
        Constraint::Min(10),    // MODEL  (flexible — grows with terminal)
        Constraint::Length(7),  // ENGINE
        Constraint::Length(10), // STATE
        Constraint::Length(8),  // PRIORITY
        Constraint::Length(6),  // MODE
        Constraint::Length(8),  // TTFT
        Constraint::Length(9),  // TOTAL
        Constraint::Length(6),  // TOKENS
        Constraint::Length(3),  // ✓/✗
    ];

    let header = Row::new(vec![
        Cell::from("ID").style(
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        ),
        Cell::from("MODEL").style(
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        ),
        Cell::from("ENGINE").style(
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        ),
        Cell::from("STATE").style(
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        ),
        Cell::from("PRIORITY").style(
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        ),
        Cell::from("MODE").style(
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        ),
        Cell::from("TTFT").style(
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        ),
        Cell::from("TOTAL").style(
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        ),
        Cell::from("TOK").style(
            Style::default()
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        ),
        Cell::from("").style(Style::default()),
    ])
    .bottom_margin(1);

    let rows: Vec<Row> = if app.recent_traces.is_empty() {
        vec![Row::new(vec![
            Cell::from(""),
            Cell::from("(no requests yet — send a chat message or press A to run a test agent)")
                .style(Style::default().fg(Color::DarkGray)),
        ])]
    } else {
        app.recent_traces
            .iter()
            .map(|trace| {
                let short_id = truncate(&trace.trace_id, 9);

                // Use model_name if available, fall back to engine preference.
                let model_display = if !trace.model_name.is_empty() {
                    trace.model_name.clone()
                } else {
                    trace.plan.selected_engine.clone()
                };

                let is_cold = trace
                    .plan
                    .reason_codes
                    .iter()
                    .any(|r| r == "MODEL_COLD_START");

                let is_cpu_spill = trace.plan.reason_codes.iter().any(|r| r == "CPU_SPILLOVER");

                let state_str = if is_cold {
                    "cold-start"
                } else if is_cpu_spill {
                    "cpu-spill"
                } else {
                    "hot"
                };
                let state_color = if is_cold {
                    Color::Yellow
                } else if is_cpu_spill {
                    Color::Magenta
                } else {
                    Color::Green
                };
                let engine_color = if is_cold || is_cpu_spill {
                    Color::Yellow
                } else {
                    Color::Cyan
                };

                let priority_color = match trace.plan.priority.to_lowercase().as_str() {
                    "critical" => Color::Red,
                    "high" => Color::Yellow,
                    _ => Color::White,
                };
                let mode_color = if trace.plan.mode == "safe" {
                    Color::Red
                } else {
                    Color::Green
                };

                let ttft_str = trace
                    .timings
                    .ttft_ms
                    .map(|ms| format!("{ms}ms"))
                    .unwrap_or_else(|| "-".into());

                let total_ms = trace.timings.total_ms;
                let total_str = if total_ms >= 1000 {
                    format!("{:.1}s", total_ms as f64 / 1000.0)
                } else {
                    format!("{total_ms}ms")
                };
                // Queued indicator fits in its own column now
                let total_display = if trace.timings.queued_ms.unwrap_or(0) > 0 {
                    format!("{total_str}+Q")
                } else {
                    total_str
                };

                let fb = if trace.plan.fallback_allowed
                    && trace
                        .plan
                        .reason_codes
                        .iter()
                        .any(|r| r == "FALLBACK_ATTEMPTED")
                {
                    "↩"
                } else {
                    ""
                };
                let (outcome_sym, outcome_color) = match trace.outcome.as_str() {
                    "completed" => (format!("✓{fb}"), Color::Green),
                    "cancelled" => (format!("⊘{fb}"), Color::Yellow),
                    "rejected" => (format!("⊗{fb}"), Color::Red),
                    _ => (format!("✗{fb}"), Color::Red),
                };

                Row::new(vec![
                    Cell::from(short_id).style(Style::default().fg(Color::DarkGray)),
                    Cell::from(model_display).style(Style::default().fg(Color::White)),
                    Cell::from(truncate(&trace.plan.selected_engine, 7))
                        .style(Style::default().fg(engine_color)),
                    Cell::from(state_str).style(Style::default().fg(state_color)),
                    Cell::from(trace.plan.priority.as_str())
                        .style(Style::default().fg(priority_color)),
                    Cell::from(trace.plan.mode.as_str()).style(Style::default().fg(mode_color)),
                    Cell::from(ttft_str).style(Style::default().fg(Color::White)),
                    Cell::from(total_display).style(Style::default().fg(Color::DarkGray)),
                    Cell::from(trace.tokens_generated.to_string())
                        .style(Style::default().fg(Color::DarkGray)),
                    Cell::from(outcome_sym).style(
                        Style::default()
                            .fg(outcome_color)
                            .add_modifier(Modifier::BOLD),
                    ),
                ])
            })
            .collect()
    };

    let table = Table::new(rows, widths)
        .header(header)
        .block(block)
        .column_spacing(1);

    f.render_widget(table, area);
}

fn draw_latency_panel(f: &mut Frame, app: &App, area: Rect) {
    let block = Block::default()
        .title(" TTFT Latency Distribution ")
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::DarkGray));

    let inner = block.inner(area);
    f.render_widget(block, area);

    if let Some(ref m) = app.metrics_snapshot {
        if m.ttft_buckets.is_empty() || m.ttft_count == 0 {
            f.render_widget(
                Paragraph::new(Span::styled(
                    "  (no latency data yet)",
                    Style::default().fg(Color::DarkGray),
                )),
                inner,
            );
            return;
        }

        // Convert cumulative buckets to per-bucket counts
        let mut per_bucket: Vec<(&str, u64)> = Vec::new();
        let mut prev = 0u64;
        for (label, cumulative) in &m.ttft_buckets {
            let count = cumulative.saturating_sub(prev);
            prev = *cumulative;
            per_bucket.push((label.as_str(), count));
        }

        let max_count = per_bucket.iter().map(|(_, c)| *c).max().unwrap_or(1).max(1);

        let mut lines: Vec<Line> = Vec::new();
        for (label, count) in &per_bucket {
            let bar_width = if inner.width > 16 {
                inner.width as usize - 16
            } else {
                10
            };
            let filled = (*count as f64 / max_count as f64 * bar_width as f64) as usize;
            let bar: String = "█".repeat(filled);
            let bar_color = if label.parse::<f64>().unwrap_or(0.0) <= 100.0 {
                Color::Green
            } else if label.parse::<f64>().unwrap_or(0.0) <= 500.0 {
                Color::Yellow
            } else {
                Color::Red
            };

            lines.push(Line::from(vec![
                Span::styled(
                    format!("{:>7}ms ", label),
                    Style::default().fg(Color::White),
                ),
                Span::styled(bar, Style::default().fg(bar_color)),
                Span::styled(format!(" {count}"), Style::default().fg(Color::DarkGray)),
            ]));
        }

        // Summary line with key counters
        lines.push(Line::from(""));
        lines.push(Line::from(vec![
            Span::styled(
                format!("  samples:{} ", m.ttft_count),
                Style::default().fg(Color::DarkGray),
            ),
            if m.cold_starts_total > 0 {
                Span::styled(
                    format!("cold:{} ", m.cold_starts_total),
                    Style::default().fg(Color::Yellow),
                )
            } else {
                Span::raw("")
            },
            if m.safe_mode_activations > 0 {
                Span::styled(
                    format!("safe-mode:{} ", m.safe_mode_activations),
                    Style::default().fg(Color::Red),
                )
            } else {
                Span::raw("")
            },
            if m.fallback_total > 0 {
                Span::styled(
                    format!("fallback:{}", m.fallback_total),
                    Style::default().fg(Color::Yellow),
                )
            } else {
                Span::raw("")
            },
        ]));

        let paragraph = Paragraph::new(lines).wrap(Wrap { trim: false });
        f.render_widget(paragraph, inner);
    } else {
        f.render_widget(
            Paragraph::new(Span::styled(
                "  (waiting for metrics...)",
                Style::default().fg(Color::DarkGray),
            )),
            inner,
        );
    }
}

fn draw_dashboard_help(f: &mut Frame, _app: &App, area: Rect) {
    let help = Line::from(vec![
        Span::raw(" "),
        key("^D/F2"),
        label("chat"),
        key("^O/F3"),
        label("models"),
        key("A"),
        label("spawn test agent"),
        key("^C"),
        label("quit"),
        sep(),
        Span::styled(
            "auto-refresh every 3s",
            Style::default().fg(Color::DarkGray),
        ),
    ]);
    f.render_widget(Paragraph::new(help), area);
}

// ── Chat view ───────────────────────────────────────────────────────

fn draw_status_bar(f: &mut Frame, app: &App, area: Rect) {
    let (status_text, pressure_color) = match &app.status {
        Some(s) => {
            let p_color = pressure_color(&s.pressure.level);
            let mut spans = vec![
                Span::styled(
                    "  MAESTRO  ",
                    Style::default()
                        .fg(Color::Black)
                        .bg(Color::Cyan)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw("  "),
                Span::styled(&s.status, Style::default().fg(Color::Green)),
                sep(),
                Span::styled(
                    format!("pressure: {}", s.pressure.level),
                    Style::default().fg(p_color),
                ),
                sep(),
                Span::raw(format!(
                    "mem: {}/{}MB",
                    s.pressure.mem_available_mb, s.pressure.mem_total_mb
                )),
                sep(),
                Span::raw(format!("swap: {}MB", s.pressure.swap_used_mb)),
            ];

            if let Some(gpu) = s.pressure.gpu_available_mb {
                spans.push(sep());
                spans.push(Span::raw(format!("gpu: {gpu}MB")));
            }

            spans.push(sep());

            let model_display = app.current_model();
            let model_color = if model_display == AUTO_MODEL {
                Color::Magenta
            } else {
                Color::Cyan
            };
            spans.push(Span::styled(
                format!("model: {model_display}"),
                Style::default()
                    .fg(model_color)
                    .add_modifier(Modifier::BOLD),
            ));

            (Line::from(spans), p_color)
        }
        None => {
            let msg = match &app.status_error {
                Some(e) => format!("  MAESTRO  │  disconnected: {e}"),
                None => "  MAESTRO  │  connecting...".to_string(),
            };
            (Line::from(msg), Color::DarkGray)
        }
    };

    let block = Block::default()
        .borders(Borders::BOTTOM)
        .border_style(Style::default().fg(pressure_color));
    let paragraph = Paragraph::new(status_text).block(block);
    f.render_widget(paragraph, area);
}

fn draw_main_area(f: &mut Frame, app: &App, area: Rect) {
    let chunks = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Length(36), Constraint::Min(40)])
        .split(area);

    draw_sidebar(f, app, chunks[0]);
    draw_chat(f, app, chunks[1]);
}

fn draw_sidebar(f: &mut Frame, app: &App, area: Rect) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(6), Constraint::Length(7)])
        .split(area);

    draw_models_panel(f, app, chunks[0]);
    draw_scheduler_panel(f, app, chunks[1]);
}

fn draw_models_panel(f: &mut Frame, app: &App, area: Rect) {
    let highlight = app.active_panel == Panel::Models;
    let border_color = if highlight {
        Color::Cyan
    } else {
        Color::DarkGray
    };

    let block = Block::default()
        .title(" Models  (Tab to switch) ")
        .borders(Borders::ALL)
        .border_style(Style::default().fg(border_color));

    let mut lines: Vec<Line> = Vec::new();

    let is_auto = app.current_model() == AUTO_MODEL;
    let auto_is_generating = app.streaming_models.contains(AUTO_MODEL);
    let auto_marker = if is_auto { "▸ " } else { "  " };
    let auto_style = if is_auto {
        Style::default()
            .fg(Color::Magenta)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(Color::Magenta)
    };
    lines.push(Line::from(vec![
        Span::raw(auto_marker),
        Span::styled("auto", auto_style),
        Span::styled(" picks best model", Style::default().fg(Color::DarkGray)),
        if auto_is_generating {
            Span::styled(
                " ⟳",
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::SLOW_BLINK),
            )
        } else {
            Span::raw("")
        },
    ]));
    lines.push(Line::from(Span::styled(
        "    based on load & pressure",
        Style::default().fg(Color::DarkGray),
    )));
    lines.push(Line::from(""));

    if let Some(ref status) = app.status {
        for model in &status.models.resident {
            let state_color = match model.state.as_str() {
                "hot" => Color::Green,
                "warming" => Color::Yellow,
                "cooling" => Color::Blue,
                _ => Color::DarkGray,
            };
            let selected = app.current_model() == model.name;
            let is_generating = app.streaming_models.contains(model.name.as_str());
            let marker = if selected { "▸ " } else { "  " };
            let name_style = if selected {
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(Color::White)
            };
            let size_mb = model.size_bytes.unwrap_or(0) / (1024 * 1024);
            let idle_label = match model.idle_secs {
                Some(s) => format!("idle {s}s"),
                None => "idle -".to_string(),
            };
            lines.push(Line::from(vec![
                Span::raw(marker),
                Span::styled(&model.name, name_style),
                Span::raw(" "),
                Span::styled(&model.state, Style::default().fg(state_color)),
                if is_generating {
                    Span::styled(
                        " ⟳",
                        Style::default()
                            .fg(Color::Cyan)
                            .add_modifier(Modifier::SLOW_BLINK),
                    )
                } else {
                    Span::raw("")
                },
            ]));
            lines.push(Line::from(vec![
                Span::raw("    "),
                Span::styled(format!("{size_mb}MB"), Style::default().fg(Color::DarkGray)),
                Span::raw("  "),
                Span::styled(idle_label, Style::default().fg(Color::DarkGray)),
            ]));
        }

        for m in &app.models {
            let already_shown = status.models.resident.iter().any(|r| r.name == m.id);
            if !already_shown {
                let selected = app.current_model() == m.id;
                let is_generating = app.streaming_models.contains(m.id.as_str());
                let marker = if selected { "▸ " } else { "  " };
                let name_style = if selected {
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(Color::DarkGray)
                };
                lines.push(Line::from(vec![
                    Span::raw(marker),
                    Span::styled(&m.id, name_style),
                    Span::raw(" "),
                    Span::styled("cold", Style::default().fg(Color::DarkGray)),
                    if is_generating {
                        Span::styled(
                            " ⟳",
                            Style::default()
                                .fg(Color::Cyan)
                                .add_modifier(Modifier::SLOW_BLINK),
                        )
                    } else {
                        Span::raw("")
                    },
                ]));
            }
        }
    } else if !app.models.is_empty() {
        for m in &app.models {
            lines.push(Line::from(Span::styled(
                format!("  {}", m.id),
                Style::default().fg(Color::DarkGray),
            )));
        }
    } else {
        lines.push(Line::from(Span::styled(
            "  waiting for daemon...",
            Style::default().fg(Color::DarkGray),
        )));
    }

    let paragraph = Paragraph::new(lines).block(block);
    f.render_widget(paragraph, area);
}

fn draw_scheduler_panel(f: &mut Frame, app: &App, area: Rect) {
    let block = Block::default()
        .title(" Scheduler ")
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::DarkGray));

    let lines = if let Some(ref s) = app.status {
        let active_color = if s.scheduler.active > 0 {
            Color::Yellow
        } else {
            Color::Green
        };
        let queue_color = if s.scheduler.queue_depth > 0 {
            Color::Yellow
        } else {
            Color::Green
        };
        vec![
            Line::from(vec![
                Span::raw("  Active:  "),
                Span::styled(
                    format!("{}/{}", s.scheduler.active, s.scheduler.max_active_streams),
                    Style::default().fg(active_color),
                ),
            ]),
            Line::from(vec![
                Span::raw("  Queued:  "),
                Span::styled(
                    format!("{}/{}", s.scheduler.queue_depth, s.scheduler.max_queue),
                    Style::default().fg(queue_color),
                ),
            ]),
            Line::from(vec![
                Span::raw("  Models:  "),
                Span::raw(format!(
                    "{} hot, {}MB",
                    s.models.hot_count, s.models.resident_size_mb
                )),
            ]),
            Line::from(vec![
                Span::raw("  Mode:    "),
                Span::styled(
                    &s.mode,
                    Style::default().fg(if s.mode == "green" || s.mode == "Green" {
                        Color::Green
                    } else {
                        Color::Yellow
                    }),
                ),
            ]),
        ]
    } else {
        vec![Line::from(Span::styled(
            "  (no data)",
            Style::default().fg(Color::DarkGray),
        ))]
    };

    let paragraph = Paragraph::new(lines).block(block);
    f.render_widget(paragraph, area);
}

fn draw_chat(f: &mut Frame, app: &App, area: Rect) {
    let highlight = app.active_panel == Panel::Chat;

    // Show a different border color when another model is generating in the background
    let other_generating = app.other_model_streaming();
    let border_color = if other_generating {
        Color::Yellow
    } else if highlight {
        Color::Cyan
    } else {
        Color::DarkGray
    };

    let model_display = app.current_model();
    let chat_title = if app.current_model_is_streaming() {
        if model_display == AUTO_MODEL {
            " Chat — auto-routing ⟳ generating ".to_string()
        } else {
            format!(" Chat — {model_display} ⟳ ")
        }
    } else if other_generating {
        let count = app.streaming_models.len();
        let label = if count == 1 {
            "1 model".to_string()
        } else {
            format!("{count} models")
        };
        format!(" Chat — {model_display}  ({label} generating in background) ")
    } else if model_display == AUTO_MODEL {
        " Chat — auto-routing (Maestro picks the best model) ".to_string()
    } else {
        format!(" Chat — {model_display} ")
    };

    let block = Block::default()
        .title(chat_title)
        .borders(Borders::ALL)
        .border_style(Style::default().fg(border_color));

    let inner = block.inner(area);
    f.render_widget(block, area);

    let mut lines: Vec<Line> = Vec::new();

    let model_label = app.current_model();
    for bubble in app.chat_history() {
        match bubble.role {
            Role::User => {
                lines.push(Line::from(vec![
                    Span::styled(
                        "you",
                        Style::default()
                            .fg(Color::Cyan)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(": ", Style::default().fg(Color::DarkGray)),
                    Span::raw(&bubble.content),
                ]));
            }
            Role::Assistant => {
                if lines.last().is_some_and(|l| !l.spans.is_empty()) {
                    lines.push(Line::from(""));
                }

                let responder = bubble.responder_model.as_deref().unwrap_or(model_label);
                let content_lines: Vec<&str> = bubble.content.split('\n').collect();
                for (i, text) in content_lines.iter().enumerate() {
                    if i == 0 {
                        lines.push(Line::from(vec![
                            Span::styled(
                                responder,
                                Style::default()
                                    .fg(Color::Green)
                                    .add_modifier(Modifier::BOLD),
                            ),
                            Span::styled(": ", Style::default().fg(Color::DarkGray)),
                            Span::raw(*text),
                        ]));
                    } else {
                        lines.push(Line::from(Span::raw(*text)));
                    }
                }

                if let Some(ref meta) = bubble.meta {
                    lines.push(Line::from(""));
                    lines.push(Line::from(vec![
                        Span::styled("  ── ", Style::default().fg(Color::DarkGray)),
                        Span::styled(&meta.trace_id, Style::default().fg(Color::DarkGray)),
                        Span::styled(" │ ", Style::default().fg(Color::DarkGray)),
                        Span::styled(
                            format!("mode={}", meta.mode),
                            Style::default().fg(Color::DarkGray),
                        ),
                        Span::styled(" │ ", Style::default().fg(Color::DarkGray)),
                        Span::styled(
                            format!("pri={}", meta.priority),
                            Style::default().fg(Color::DarkGray),
                        ),
                        Span::styled(" │ ", Style::default().fg(Color::DarkGray)),
                        Span::styled(
                            format!("ttft={}ms", meta.ttft_ms),
                            Style::default().fg(Color::DarkGray),
                        ),
                        Span::styled(" │ ", Style::default().fg(Color::DarkGray)),
                        Span::styled(
                            &meta.model_state,
                            Style::default().fg(if meta.model_state == "hot" {
                                Color::Green
                            } else {
                                Color::Yellow
                            }),
                        ),
                        Span::styled(" ──", Style::default().fg(Color::DarkGray)),
                    ]));
                }

                lines.push(Line::from(""));
            }
            Role::System => {
                lines.push(Line::from(Span::styled(
                    &bubble.content,
                    Style::default().fg(Color::Red),
                )));
                lines.push(Line::from(""));
            }
        }
    }

    if app.current_model_is_streaming() {
        lines.push(Line::from(Span::styled(
            "▍",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::SLOW_BLINK),
        )));
    }

    if lines.is_empty() {
        lines = build_welcome(model_label);
    }

    let total_lines = lines.len() as u16;
    let visible_height = inner.height;
    let max_scroll = total_lines.saturating_sub(visible_height);

    let scroll = if app.chat_pinned_to_bottom {
        max_scroll
    } else {
        max_scroll.saturating_sub(app.chat_scroll)
    };

    let paragraph = Paragraph::new(lines)
        .wrap(Wrap { trim: false })
        .scroll((scroll, 0));
    f.render_widget(paragraph, inner);

    if !app.chat_pinned_to_bottom && app.chat_scroll > 0 {
        let indicator = Line::from(Span::styled(
            " ↑ scroll (End to return) ",
            Style::default().fg(Color::DarkGray),
        ));
        let indicator_area = Rect {
            x: inner.x,
            y: inner.y,
            width: inner.width,
            height: 1,
        };
        f.render_widget(Paragraph::new(indicator), indicator_area);
    }
}

fn build_welcome(current_model: &str) -> Vec<Line<'static>> {
    let model_note = if current_model == AUTO_MODEL {
        "Auto-routing is active — Maestro will pick the best loaded model."
    } else {
        "Press Tab to switch models or select auto-routing."
    };

    vec![
        Line::from(""),
        Line::from(Span::styled(
            "  Welcome to Maestro",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from(Span::styled(
            format!("  {model_note}"),
            Style::default().fg(Color::DarkGray),
        )),
        Line::from(""),
        Line::from(Span::styled(
            "  Getting started:",
            Style::default().fg(Color::White),
        )),
        Line::from(""),
        Line::from(vec![
            Span::styled(
                "    Enter",
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("    Send a message", Style::default().fg(Color::DarkGray)),
        ]),
        Line::from(vec![
            Span::styled(
                "    Tab",
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "      Switch models (auto → model1 → ...)",
                Style::default().fg(Color::DarkGray),
            ),
        ]),
        Line::from(vec![
            Span::styled(
                "    Ctrl+P",
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "   Pull a new model from the registry",
                Style::default().fg(Color::DarkGray),
            ),
        ]),
        Line::from(vec![
            Span::styled(
                "    Ctrl+L",
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "   Load the selected model into memory",
                Style::default().fg(Color::DarkGray),
            ),
        ]),
        Line::from(vec![
            Span::styled(
                "    Ctrl+U",
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "   Unload a model from memory",
                Style::default().fg(Color::DarkGray),
            ),
        ]),
        Line::from(vec![
            Span::styled(
                "    ↑/↓",
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "      Scroll chat history (End to jump back)",
                Style::default().fg(Color::DarkGray),
            ),
        ]),
        Line::from(vec![
            Span::styled(
                "    ^D/F2",
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "    Toggle the resource dashboard",
                Style::default().fg(Color::DarkGray),
            ),
        ]),
        Line::from(vec![
            Span::styled(
                "    ^O/F3",
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "    Browse and manage loaded models",
                Style::default().fg(Color::DarkGray),
            ),
        ]),
        Line::from(""),
        Line::from(Span::styled(
            "  Each model keeps its own chat history.",
            Style::default().fg(Color::DarkGray),
        )),
        Line::from(Span::styled(
            "  Responses include trace IDs, timing, and pressure info.",
            Style::default().fg(Color::DarkGray),
        )),
        Line::from(""),
        Line::from(Span::styled(
            "  Type a message below to begin.",
            Style::default().fg(Color::White),
        )),
    ]
}

fn draw_input_bar(f: &mut Frame, app: &App, area: Rect) {
    match app.input_mode {
        InputMode::PullModel => {
            let block = Block::default()
                .title(" Pull model — enter name (e.g. llama3.2:3b) ")
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::Yellow));

            let input_text = Line::from(vec![
                Span::styled("  model: ", Style::default().fg(Color::Yellow)),
                Span::raw(&app.pull_input),
                Span::styled(
                    "▍",
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::SLOW_BLINK),
                ),
            ]);

            let paragraph = Paragraph::new(input_text).block(block);
            f.render_widget(paragraph, area);
        }
        InputMode::Chat => {
            let model_label = app.current_model();
            let current_streaming = app.current_model_is_streaming();
            let other_streaming = app.other_model_streaming();

            let (title, border_color) = if let Some(ref op) = app.model_op_status {
                (format!(" [{model_label}] — {op} "), Color::Yellow)
            } else if current_streaming {
                (
                    format!(" [{model_label}] — generating… Esc to cancel "),
                    Color::Cyan,
                )
            } else if other_streaming {
                let count = app.streaming_models.len();
                let hint = if count == 1 {
                    "1 model generating in background".to_string()
                } else {
                    format!("{count} models generating in background")
                };
                (
                    format!(" [{model_label}]  {hint} — Tab to switch "),
                    Color::Yellow,
                )
            } else if model_label == AUTO_MODEL {
                (
                    " [auto] Maestro picks the best model ".to_string(),
                    Color::Cyan,
                )
            } else {
                (format!(" [{model_label}] "), Color::Cyan)
            };

            let block = Block::default()
                .title(title)
                .borders(Borders::ALL)
                .border_style(Style::default().fg(border_color));

            let input_text = if current_streaming {
                Line::from(Span::styled(
                    "  generating… press Esc to cancel",
                    Style::default().fg(Color::DarkGray),
                ))
            } else {
                Line::from(vec![
                    Span::styled("  ▸ ", Style::default().fg(Color::Cyan)),
                    Span::raw(&app.input),
                    Span::styled(
                        "▍",
                        Style::default()
                            .fg(Color::Cyan)
                            .add_modifier(Modifier::SLOW_BLINK),
                    ),
                ])
            };

            let paragraph = Paragraph::new(input_text).block(block);
            f.render_widget(paragraph, area);
        }
    }
}

fn draw_help_bar(f: &mut Frame, app: &App, area: Rect) {
    let help = match app.input_mode {
        InputMode::PullModel => Line::from(vec![
            Span::raw(" "),
            key("Enter"),
            label("pull"),
            key("Esc"),
            label("cancel"),
        ]),
        InputMode::Chat => Line::from(vec![
            Span::raw(" "),
            key("Tab"),
            label("model"),
            key("Enter"),
            label("send"),
            key("↑↓"),
            label("scroll"),
            key("^D/F2"),
            label("dashboard"),
            key("^O/F3"),
            label("models"),
            key("^P"),
            label("pull"),
            key("^L"),
            label("load"),
            key("^U"),
            label("unload"),
            key("Esc"),
            label("cancel"),
            key("^C"),
            label("quit"),
        ]),
    };
    let paragraph = Paragraph::new(help);
    f.render_widget(paragraph, area);
}

// ── Models view ──────────────────────────────────────────────────────

fn draw_models_view(f: &mut Frame, app: &App) {
    let outer = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3), // header
            Constraint::Min(10),   // table
            Constraint::Length(1), // help bar
        ])
        .split(f.area());

    draw_models_header(f, app, outer[0]);
    draw_models_detail_table(f, app, outer[1]);
    draw_models_help(f, outer[2]);
}

fn draw_models_header(f: &mut Frame, app: &App, area: Rect) {
    let n = app.models_detail.len();
    let hot = app
        .models_detail
        .iter()
        .filter(|m| m.state == "hot")
        .count();

    let spans = vec![
        Span::styled(
            "  MAESTRO MODELS  ",
            Style::default()
                .fg(Color::Black)
                .bg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw("  "),
        Span::styled(format!("{n} model(s)"), Style::default().fg(Color::White)),
        sep(),
        Span::styled(
            format!("{hot} hot"),
            Style::default().fg(if hot > 0 {
                Color::Green
            } else {
                Color::DarkGray
            }),
        ),
    ];

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Cyan));
    let p = Paragraph::new(Line::from(spans)).block(block);
    f.render_widget(p, area);
}

fn draw_models_detail_table(f: &mut Frame, app: &App, area: Rect) {
    let block = Block::default()
        .title(" Models  [↑↓/jk] navigate  [Esc/q] back ")
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Cyan));

    let widths = [
        Constraint::Min(28),    // NAME
        Constraint::Length(10), // ENGINE
        Constraint::Length(7),  // HW
        Constraint::Length(9),  // STATE
        Constraint::Length(9),  // SIZE
        Constraint::Length(10), // VRAM
        Constraint::Length(8),  // CONTEXT
        Constraint::Length(9),  // DEFAULT
    ];

    let header = Row::new(vec![
        Cell::from("NAME").style(
            Style::default()
                .fg(Color::DarkGray)
                .add_modifier(Modifier::BOLD),
        ),
        Cell::from("ENGINE").style(
            Style::default()
                .fg(Color::DarkGray)
                .add_modifier(Modifier::BOLD),
        ),
        Cell::from("HW").style(
            Style::default()
                .fg(Color::DarkGray)
                .add_modifier(Modifier::BOLD),
        ),
        Cell::from("STATE").style(
            Style::default()
                .fg(Color::DarkGray)
                .add_modifier(Modifier::BOLD),
        ),
        Cell::from("SIZE").style(
            Style::default()
                .fg(Color::DarkGray)
                .add_modifier(Modifier::BOLD),
        ),
        Cell::from("VRAM").style(
            Style::default()
                .fg(Color::DarkGray)
                .add_modifier(Modifier::BOLD),
        ),
        Cell::from("CTX").style(
            Style::default()
                .fg(Color::DarkGray)
                .add_modifier(Modifier::BOLD),
        ),
        Cell::from("DEFAULT").style(
            Style::default()
                .fg(Color::DarkGray)
                .add_modifier(Modifier::BOLD),
        ),
    ])
    .bottom_margin(1);

    let rows: Vec<Row> = if app.models_detail.is_empty() {
        vec![Row::new(vec![Cell::from(Span::styled(
            "  no models loaded — is maestrod running?",
            Style::default().fg(Color::DarkGray),
        ))])]
    } else {
        app.models_detail
            .iter()
            .enumerate()
            .map(|(i, m)| {
                let selected = i == app.models_detail_cursor;

                let state_color = match m.state.as_str() {
                    "hot" => Color::Green,
                    "warming" => Color::Yellow,
                    "cooling" => Color::Yellow,
                    "cold" => Color::DarkGray,
                    _ => Color::Gray,
                };
                let state_indicator = match m.state.as_str() {
                    "hot" => "● hot",
                    "warming" => "◑ warming",
                    "cooling" => "◑ cooling",
                    _ => "○ cold",
                };

                let hw_color = match m.hardware.as_str() {
                    "gpu" => Color::Magenta,
                    "cpu" => Color::Blue,
                    _ => Color::Gray,
                };

                let default_cell = if m.is_default {
                    Cell::from(Span::styled("✓ default", Style::default().fg(Color::Cyan)))
                } else {
                    Cell::from(Span::raw(""))
                };

                let row_style = if selected {
                    Style::default().bg(Color::DarkGray)
                } else {
                    Style::default()
                };

                Row::new(vec![
                    Cell::from(truncate(&m.id, 26)).style(Style::default().fg(Color::White)),
                    Cell::from(truncate(&m.engine, 9)).style(Style::default().fg(Color::Cyan)),
                    Cell::from(m.hardware.as_str()).style(Style::default().fg(hw_color)),
                    Cell::from(state_indicator).style(Style::default().fg(state_color)),
                    Cell::from(m.size_display.as_deref().unwrap_or("—").to_string())
                        .style(Style::default().fg(Color::White)),
                    Cell::from(
                        m.size_vram_display
                            .as_deref()
                            .unwrap_or("—")
                            .to_string(),
                    )
                    .style(Style::default().fg(Color::Magenta)),
                    Cell::from(
                        m.context_size
                            .map(|c| format!("{}", c))
                            .unwrap_or_else(|| "—".to_string()),
                    )
                    .style(Style::default().fg(Color::DarkGray)),
                    default_cell,
                ])
                .style(row_style)
            })
            .collect()
    };

    let table = Table::new(rows, widths)
        .header(header)
        .block(block)
        .column_spacing(1);

    f.render_widget(table, area);
}

fn draw_models_help(f: &mut Frame, area: Rect) {
    let help = Line::from(vec![
        Span::raw(" "),
        key("↑↓/jk"),
        label("navigate"),
        key("^O/F3"),
        label("models"),
        key("^D/F2"),
        label("dashboard"),
        key("Esc/q"),
        label("back to chat"),
        key("^C"),
        label("quit"),
    ]);
    f.render_widget(Paragraph::new(help), area);
}

// ── Helpers ─────────────────────────────────────────────────────────

fn sep<'a>() -> Span<'a> {
    Span::styled("  │  ", Style::default().fg(Color::DarkGray))
}

fn key(text: &str) -> Span<'_> {
    Span::styled(
        text,
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
    )
}

fn label(text: &str) -> Span<'_> {
    Span::styled(format!(" {text}  "), Style::default().fg(Color::DarkGray))
}

fn pressure_color(level: &str) -> Color {
    match level {
        "green" | "Green" => Color::Green,
        "yellow" | "Yellow" => Color::Yellow,
        "red" | "Red" => Color::Red,
        _ => Color::Gray,
    }
}
