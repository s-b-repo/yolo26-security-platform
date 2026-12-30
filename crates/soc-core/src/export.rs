use std::fmt::Write;

use chrono::SecondsFormat;

use crate::types::SecurityEvent;

/// Escapes a single CSV field according to RFC 4180 while neutralizing spreadsheet
/// formula injection (DDE / CSV injection).
///
/// Any field beginning with `=`, `+`, `-`, `@`, `\t`, `\r`, or `\n` — or whose first non-whitespace
/// character is `=`, `+`, `-`, or `@` — is prefixed with a single quote (`'`) before RFC 4180
/// quoting is applied. Fields containing `,`, `"`, `\r`, or `\n` are wrapped in double quotes with
/// embedded `"` doubled as `""`.
pub fn csv_escape_field(raw: &str) -> String {
    let needs_formula_guard = raw.starts_with(['=', '+', '-', '@', '\t', '\r', '\n'])
        || raw.trim_start().starts_with(['=', '+', '-', '@']);

    let needs_quotes = raw
        .bytes()
        .any(|b| matches!(b, b',' | b'"' | b'\r' | b'\n'));

    if !needs_formula_guard && !needs_quotes {
        return raw.to_string();
    }

    let mut out = String::with_capacity(raw.len() + 4);
    if needs_quotes {
        out.push('"');
    }
    if needs_formula_guard {
        out.push('\'');
    }
    if needs_quotes {
        for ch in raw.chars() {
            if ch == '"' {
                out.push('"');
                out.push('"');
            } else {
                out.push(ch);
            }
        }
        out.push('"');
    } else {
        out.push_str(raw);
    }
    out
}

/// Exports security events as RFC 4180 CSV with CRLF line endings and CSV formula-injection
/// neutralization on every cell.
pub fn events_to_csv(events: &[SecurityEvent]) -> String {
    const HEADER: &str = "id,timestamp,cameraId,type,severity,status,object,personTrack,confidence,framesConfirmed,zone,model,ruleId,acknowledgedBy,acknowledgedAt,summary,notes\r\n";

    let mut out = String::with_capacity(HEADER.len() + events.len().saturating_mul(256));
    out.push_str(HEADER);

    for evt in events {
        let ts = evt.timestamp.to_rfc3339_opts(SecondsFormat::Millis, true);
        let ack_at = evt
            .acknowledged_at
            .map(|dt| dt.to_rfc3339_opts(SecondsFormat::Millis, true))
            .unwrap_or_default();
        let person_track = evt
            .person_track
            .map(|n| n.to_string())
            .unwrap_or_default();
        let confidence = format!("{:.3}", evt.confidence);
        let frames = evt.frames_confirmed.to_string();

        let fields: [&str; 17] = [
            evt.id.as_str(),
            ts.as_str(),
            evt.camera_id.as_str(),
            evt.event_type.as_str(),
            evt.severity.as_str(),
            evt.status.as_str(),
            evt.object.as_deref().unwrap_or(""),
            person_track.as_str(),
            confidence.as_str(),
            frames.as_str(),
            evt.zone.as_deref().unwrap_or(""),
            evt.model.as_str(),
            evt.rule_id.as_deref().unwrap_or(""),
            evt.acknowledged_by.as_deref().unwrap_or(""),
            ack_at.as_str(),
            evt.summary.as_str(),
            evt.notes.as_deref().unwrap_or(""),
        ];

        for (idx, field) in fields.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            let escaped = csv_escape_field(field);
            let _ = write!(out, "{escaped}");
        }
        out.push_str("\r\n");
    }

    out
}
