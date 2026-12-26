use crate::YtClient;
use crate::error::{Result, YtError};
use crate::types::{CaptionTrack, Transcript, TranscriptCue};
use serde_json::Value;
use std::fmt::Write;

pub fn build_timedtext_url(base_url: &str, fmt: &str, tlang: Option<&str>) -> String {
    build_timedtext_url_opt(base_url, Some(fmt), tlang)
}

fn build_timedtext_url_opt(base_url: &str, fmt: Option<&str>, tlang: Option<&str>) -> String {
    let drop_tlang = tlang.is_some();
    let fmt_clean = fmt.map(str::trim).filter(|f| !f.is_empty());
    let tlang_clean = tlang.map(str::trim).filter(|l| !l.is_empty());

    if let Ok(mut parsed) = url::Url::parse(base_url) {
        let retained: Vec<(String, String)> = parsed
            .query_pairs()
            .filter(|(k, _)| k != "fmt" && !(drop_tlang && k == "tlang"))
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        parsed.set_query(None);
        if !retained.is_empty() || fmt_clean.is_some() || tlang_clean.is_some() {
            let mut qp = parsed.query_pairs_mut();
            for (k, v) in retained {
                qp.append_pair(&k, &v);
            }
            if let Some(f) = fmt_clean {
                qp.append_pair("fmt", f);
            }
            if let Some(lang) = tlang_clean {
                qp.append_pair("tlang", lang);
            }
        }
        return parsed.to_string();
    }

    let (base_no_frag, frag) = match base_url.split_once('#') {
        Some((b, f)) => (b, Some(f)),
        None => (base_url, None),
    };
    let (path, query) = base_no_frag.split_once('?').unwrap_or((base_no_frag, ""));
    let mut pairs: Vec<String> = query
        .split('&')
        .filter(|kv| !kv.is_empty())
        .filter(|kv| {
            let k = kv.split_once('=').map_or(*kv, |(k, _)| k);
            k != "fmt" && !(drop_tlang && k == "tlang")
        })
        .map(str::to_string)
        .collect();
    let enc = |s: &str| -> String {
        url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
    };
    if let Some(f) = fmt_clean {
        pairs.push(format!("fmt={}", enc(f)));
    }
    if let Some(lang) = tlang_clean {
        pairs.push(format!("tlang={}", enc(lang)));
    }
    let mut out = if pairs.is_empty() {
        path.to_string()
    } else {
        format!("{path}?{}", pairs.join("&"))
    };
    if let Some(f) = frag {
        out.push('#');
        out.push_str(f);
    }
    out
}

pub fn parse_transcript(body: &str) -> Vec<TranscriptCue> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }

    if let Some(cues) = parse_json3(trimmed) {
        return cues;
    }

    if trimmed.starts_with("WEBVTT") || body.contains("-->") {
        let cues = parse_webvtt(body);
        if !cues.is_empty() {
            return cues;
        }
    }

    parse_xml(body)
}

fn parse_json3(trimmed: &str) -> Option<Vec<TranscriptCue>> {
    let v: Value = serde_json::from_str(trimmed).ok()?;
    let events = v.get("events")?.as_array()?;
    let mut cues = Vec::new();
    for ev in events {
        let start_ms = ev.get("tStartMs").and_then(Value::as_u64).unwrap_or(0);
        let dur_ms = ev.get("dDurationMs").and_then(Value::as_u64).unwrap_or(0);
        let end_ms = start_ms.saturating_add(dur_ms).max(start_ms);

        let mut raw = String::new();
        for seg in ev.get("segs").and_then(Value::as_array).into_iter().flatten() {
            if let Some(u) = seg.get("utf8").and_then(Value::as_str) {
                raw.push_str(u);
            }
        }
        let text = normalize_whitespace(&raw);
        if !text.is_empty() {
            cues.push(TranscriptCue {
                start_ms,
                end_ms,
                text,
            });
        }
    }
    Some(cues)
}

fn parse_webvtt(body: &str) -> Vec<TranscriptCue> {
    let mut cues = Vec::new();
    let mut cur_times: Option<(u64, u64)> = None;
    let mut cur_lines: Vec<String> = Vec::new();
    let mut prev_trailing_line: Option<String> = None;
    let mut prev_end_ms: Option<u64> = None;

    let flush = |times: Option<(u64, u64)>,
                 lines: &mut Vec<String>,
                 prev_trailing: &mut Option<String>,
                 prev_end: &mut Option<u64>,
                 out: &mut Vec<TranscriptCue>| {
        if let Some((start_ms, raw_end_ms)) = times {
            let end_ms = raw_end_ms.max(start_ms);
            let is_adjacent = prev_end.is_some_and(|pe| start_ms <= pe.saturating_add(500));
            let mut dropped_leading = false;
            if is_adjacent
                && let Some(prev) = prev_trailing.as_deref()
                && lines.first().map(String::as_str) == Some(prev)
            {
                lines.remove(0);
                dropped_leading = true;
            }
            if !lines.is_empty() {
                *prev_trailing = lines.last().cloned();
                *prev_end = Some(end_ms);
                out.push(TranscriptCue {
                    start_ms,
                    end_ms,
                    text: lines.join("\n"),
                });
            } else if dropped_leading {
                *prev_end = Some(prev_end.map_or(end_ms, |pe| pe.max(end_ms)));
            }
        }
        lines.clear();
    };

    for raw_line in body.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.trim().is_empty() {
            flush(
                cur_times.take(),
                &mut cur_lines,
                &mut prev_trailing_line,
                &mut prev_end_ms,
                &mut cues,
            );
            continue;
        }
        if let Some(times) = parse_vtt_timing_line(line) {
            flush(
                cur_times.take(),
                &mut cur_lines,
                &mut prev_trailing_line,
                &mut prev_end_ms,
                &mut cues,
            );
            cur_times = Some(times);
            continue;
        }
        if cur_times.is_some() {
            let stripped = strip_vtt_tags(line);
            let decoded = decode_html_entities(&stripped);
            let cleaned = normalize_whitespace(&decoded);
            if !cleaned.is_empty() {
                cur_lines.push(cleaned);
            }
        }
    }

    flush(
        cur_times.take(),
        &mut cur_lines,
        &mut prev_trailing_line,
        &mut prev_end_ms,
        &mut cues,
    );
    cues
}

fn parse_vtt_timing_line(line: &str) -> Option<(u64, u64)> {
    let (left, right) = line.split_once("-->")?;
    let start = parse_vtt_timestamp(left.split_whitespace().next_back()?)?;
    let end = parse_vtt_timestamp(right.split_whitespace().next()?)?;
    Some((start, end))
}

fn parse_vtt_timestamp(raw: &str) -> Option<u64> {
    let normalized = raw.trim().replace(',', ".");
    let (hms, ms_str) = match normalized.split_once('.') {
        Some((a, b)) => (a, b),
        None => (normalized.as_str(), "0"),
    };
    if !ms_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let ms: u64 = match ms_str.len() {
        0 => 0,
        1 => ms_str.parse::<u64>().ok()? * 100,
        2 => ms_str.parse::<u64>().ok()? * 10,
        _ => ms_str[..3].parse::<u64>().ok()?,
    };
    let parts: Vec<&str> = hms.split(':').collect();
    let secs: u64 = match parts.as_slice() {
        [m, s] => {
            let m: u64 = m.parse().ok()?;
            let s: u64 = s.parse().ok()?;
            m.checked_mul(60)?.checked_add(s)?
        }
        [h, m, s] => {
            let h: u64 = h.parse().ok()?;
            let m: u64 = m.parse().ok()?;
            let s: u64 = s.parse().ok()?;
            h.checked_mul(3600)?
                .checked_add(m.checked_mul(60)?)?
                .checked_add(s)?
        }
        _ => return None,
    };
    secs.checked_mul(1000)?.checked_add(ms)
}

fn strip_vtt_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut tag_buf: Option<String> = None;
    for ch in input.chars() {
        match (&mut tag_buf, ch) {
            (None, '<') => {
                tag_buf = Some(String::new());
            }
            (None, _) => out.push(ch),
            (Some(_), '>') => {
                tag_buf = None;
            }
            (Some(buf), '<') => {
                out.push('<');
                out.push_str(buf);
                buf.clear();
            }
            (Some(buf), _) => buf.push(ch),
        }
    }
    if let Some(buf) = tag_buf {
        out.push('<');
        out.push_str(&buf);
    }
    out
}

fn parse_xml(body: &str) -> Vec<TranscriptCue> {
    let legacy = parse_xml_text_cues(body);
    if !legacy.is_empty() {
        return legacy;
    }
    parse_xml_srv3_cues(body)
}

fn parse_xml_text_cues(body: &str) -> Vec<TranscriptCue> {
    let mut cues = Vec::new();
    let mut rest = body;
    while let Some(pos) = rest.find("<text") {
        let after = &rest[pos + 5..];
        let Some(first) = after.chars().next() else {
            break;
        };
        if first != '>' && !first.is_whitespace() {
            rest = after;
            continue;
        }
        let Some(gt) = after.find('>') else {
            break;
        };
        let attrs = &after[..gt];
        if attrs.trim_end().ends_with('/') {
            rest = &after[gt + 1..];
            continue;
        }
        let content = &after[gt + 1..];
        let Some(close) = content.find("</text>") else {
            break;
        };
        let start_secs = extract_xml_attr(attrs, "start")
            .and_then(|s| s.parse::<f64>().ok())
            .unwrap_or(0.0);
        let dur_secs = extract_xml_attr(attrs, "dur")
            .and_then(|d| d.parse::<f64>().ok())
            .unwrap_or(0.0);
        let start_ms = (start_secs.max(0.0) * 1000.0).round() as u64;
        let dur_ms = (dur_secs.max(0.0) * 1000.0).round() as u64;
        let end_ms = start_ms.saturating_add(dur_ms);

        let decoded = decode_html_entities(&content[..close]);
        let text = normalize_whitespace(&decoded);
        if !text.is_empty() {
            cues.push(TranscriptCue {
                start_ms,
                end_ms,
                text,
            });
        }
        rest = &content[close + 7..];
    }
    cues
}

fn parse_xml_srv3_cues(body: &str) -> Vec<TranscriptCue> {
    let scope = if let Some(b_start) = body.find("<body") {
        let after_body = &body[b_start + 5..];
        if let Some(gt) = after_body.find('>') {
            let inner = &after_body[gt + 1..];
            match inner.find("</body>") {
                Some(end) => &inner[..end],
                None => inner,
            }
        } else {
            body
        }
    } else {
        body
    };

    let mut cues = Vec::new();
    let mut rest = scope;
    while let Some(pos) = rest.find("<p") {
        let after = &rest[pos + 2..];
        let Some(first) = after.chars().next() else {
            break;
        };
        if first != '>' && !first.is_whitespace() {
            rest = after;
            continue;
        }
        let Some(gt) = after.find('>') else {
            break;
        };
        let attrs = &after[..gt];
        if attrs.trim_end().ends_with('/') {
            rest = &after[gt + 1..];
            continue;
        }
        let content = &after[gt + 1..];
        let Some(close) = content.find("</p>") else {
            break;
        };
        if let Some(start_ms) = extract_xml_attr(attrs, "t").and_then(|s| s.parse::<u64>().ok()) {
            let dur_ms = extract_xml_attr(attrs, "d")
                .and_then(|d| d.parse::<u64>().ok())
                .unwrap_or(0);
            let end_ms = start_ms.saturating_add(dur_ms);
            let stripped = strip_vtt_tags(&content[..close]);
            let decoded = decode_html_entities(&stripped);
            let text = normalize_whitespace(&decoded);
            if !text.is_empty() {
                cues.push(TranscriptCue {
                    start_ms,
                    end_ms,
                    text,
                });
            }
        }
        rest = &content[close + 4..];
    }
    cues
}

fn extract_xml_attr<'a>(attrs: &'a str, name: &str) -> Option<&'a str> {
    for quote in ['"', '\''] {
        let needle = format!("{name}={quote}");
        let mut from = 0;
        while let Some(rel) = attrs[from..].find(&needle) {
            let idx = from + rel;
            let boundary_ok = idx == 0 || attrs.as_bytes()[idx - 1].is_ascii_whitespace();
            if boundary_ok {
                let val = &attrs[idx + needle.len()..];
                if let Some(end) = val.find(quote) {
                    return Some(&val[..end]);
                }
            }
            from = idx + needle.len();
        }
    }
    None
}

fn decode_html_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        if let Some(semi) = after.find(';').filter(|&i| i <= 12) {
            let entity = &after[..semi];
            let decoded: Option<char> = match entity {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" | "#39" => Some('\''),
                "nbsp" => Some(' '),
                _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                    u32::from_str_radix(&entity[2..], 16)
                        .ok()
                        .and_then(char::from_u32)
                }
                _ if entity.starts_with('#') => entity[1..]
                    .parse::<u32>()
                    .ok()
                    .and_then(char::from_u32),
                _ => None,
            };
            if let Some(ch) = decoded {
                out.push(ch);
                rest = &after[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after;
    }
    out.push_str(rest);
    out
}

fn normalize_whitespace(input: &str) -> String {
    input.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn escape_vtt_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

fn format_timestamp(ms: u64, sep: char) -> String {
    let total_secs = ms / 1000;
    let millis = ms % 1000;
    let secs = total_secs % 60;
    let mins = (total_secs / 60) % 60;
    let hours = total_secs / 3600;
    format!("{hours:02}:{mins:02}:{secs:02}{sep}{millis:03}")
}

impl Transcript {
    fn effective_cue_end_ms(&self, idx: usize, cue: &TranscriptCue) -> u64 {
        if cue.end_ms <= cue.start_ms {
            match self.cues.get(idx + 1) {
                Some(next) if next.start_ms > cue.start_ms => {
                    next.start_ms.min(cue.start_ms.saturating_add(2500))
                }
                _ => cue.start_ms.saturating_add(2000),
            }
        } else {
            cue.end_ms
        }
    }

    pub fn to_vtt(&self) -> String {
        let mut out = String::from("WEBVTT\n\n");
        for (idx, cue) in self.cues.iter().enumerate() {
            let end_ms = self.effective_cue_end_ms(idx, cue);
            let _ = writeln!(out, "{}", idx + 1);
            let _ = writeln!(
                out,
                "{} --> {}",
                format_timestamp(cue.start_ms, '.'),
                format_timestamp(end_ms, '.')
            );
            let _ = writeln!(out, "{}\n", escape_vtt_text(cue.text.trim()));
        }
        out
    }

    pub fn to_srt(&self) -> String {
        let mut out = String::new();
        for (idx, cue) in self.cues.iter().enumerate() {
            let end_ms = self.effective_cue_end_ms(idx, cue);
            let _ = writeln!(out, "{}", idx + 1);
            let _ = writeln!(
                out,
                "{} --> {}",
                format_timestamp(cue.start_ms, ','),
                format_timestamp(end_ms, ',')
            );
            let _ = writeln!(out, "{}\n", cue.text.trim());
        }
        out
    }

    pub fn to_plain_text(&self) -> String {
        self.cues
            .iter()
            .map(|c| c.text.trim())
            .filter(|t| !t.is_empty())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

impl YtClient {
    pub async fn fetch_transcript(
        &self,
        track: &CaptionTrack,
        translate_lang: Option<&str>,
    ) -> Result<Transcript> {
        let raw_url = if !track.base_url.is_empty() {
            &track.base_url
        } else {
            &track.url
        };
        if raw_url.is_empty() {
            return Err(YtError::UnexpectedResponse(
                "caption track has no URL".into(),
            ));
        }
        let lang = translate_lang
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .unwrap_or(&track.lang)
            .to_string();
        let cookie = self.web_cookie_header();
        let formats: [Option<&str>; 4] = [Some("json3"), Some("vtt"), Some("srv3"), None];
        let mut saw_ok_empty = false;
        let mut last_http_err: Option<YtError> = None;

        for fmt in formats {
            let url = build_timedtext_url_opt(raw_url, fmt, translate_lang);
            let mut req = self.http_client().get(&url);
            if let Some(ref c) = cookie {
                req = req.header("Cookie", c);
            }
            let resp = match req.send().await {
                Ok(r) => r,
                Err(e) if saw_ok_empty => {
                    tracing::debug!(?fmt, error = %e, "timedtext fallback request failed");
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            let status = resp.status().as_u16();
            let body = match resp.text().await {
                Ok(b) => b,
                Err(e) if saw_ok_empty => {
                    tracing::debug!(?fmt, error = %e, "timedtext fallback body read failed");
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            if status >= 400 {
                let err = YtError::HttpStatus {
                    status,
                    url,
                    body: body.chars().take(300).collect(),
                };
                if matches!(status, 400 | 404) {
                    last_http_err = Some(err);
                    continue;
                }
                if saw_ok_empty {
                    continue;
                }
                return Err(err);
            }
            saw_ok_empty = true;
            let cues = parse_transcript(&body);
            if !cues.is_empty() {
                return Ok(Transcript {
                    lang,
                    name: track.name.clone(),
                    cues,
                });
            }
        }

        if saw_ok_empty {
            return Ok(Transcript {
                lang,
                name: track.name.clone(),
                cues: Vec::new(),
            });
        }
        if let Some(err) = last_http_err {
            return Err(err);
        }
        Ok(Transcript {
            lang,
            name: track.name.clone(),
            cues: Vec::new(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timedtext_url_replaces_srv3_and_adds_tlang() {
        let base = "https://www.youtube.com/api/timedtext?v=dQw4w9WgXcQ&lang=en&fmt=srv3&tlang=fr";
        let out = build_timedtext_url(base, "json3", Some("es"));
        let parsed = url::Url::parse(&out).unwrap();
        let pairs: std::collections::HashMap<_, _> = parsed.query_pairs().into_owned().collect();
        assert_eq!(pairs.get("v").map(String::as_str), Some("dQw4w9WgXcQ"));
        assert_eq!(pairs.get("lang").map(String::as_str), Some("en"));
        assert_eq!(pairs.get("fmt").map(String::as_str), Some("json3"));
        assert_eq!(pairs.get("tlang").map(String::as_str), Some("es"));
        assert!(!out.contains("srv3"));
    }

    #[test]
    fn parses_json3_transcript() {
        let json3 = r#"{
            "events": [
                { "tStartMs": 500, "wpWinPosId": 1 },
                { "tStartMs": 1200, "dDurationMs": 2300, "segs": [{ "utf8": "Hello " }, { "utf8": "world!\n" }] },
                { "tStartMs": 4000, "segs": [{ "utf8": "No duration" }] },
                { "tStartMs": 5000, "dDurationMs": 1000, "segs": [{ "utf8": "   " }] }
            ]
        }"#;
        let cues = parse_transcript(json3);
        assert_eq!(cues.len(), 2);
        assert_eq!(
            cues[0],
            TranscriptCue {
                start_ms: 1200,
                end_ms: 3500,
                text: "Hello world!".into(),
            }
        );
        assert_eq!(
            cues[1],
            TranscriptCue {
                start_ms: 4000,
                end_ms: 4000,
                text: "No duration".into(),
            }
        );
    }

    #[test]
    fn parses_webvtt_with_tags_entities_and_dedup() {
        let vtt = "\
WEBVTT
Kind: captions
Language: en

00:01.200 --> 00:03.400 align:start
<c>Hello</c><00:00:02.000><c> &amp; welcome</c>

00:00:03.400 --> 00:00:03.500
Hello &amp; welcome

00:00:03.500 --> 00:00:06.000
Hello &amp; welcome
Second &lt;line&gt;
";
        let cues = parse_transcript(vtt);
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0].start_ms, 1200);
        assert_eq!(cues[0].end_ms, 3400);
        assert_eq!(cues[0].text, "Hello & welcome");
        assert_eq!(cues[1].start_ms, 3500);
        assert_eq!(cues[1].end_ms, 6000);
        assert_eq!(cues[1].text, "Second <line>");
    }

    #[test]
    fn parses_xml_transcript_entities() {
        let xml = r#"<transcript><text start="1.5" dur="2.25">Rust &amp; &quot;Safe&quot; &lt;Code&gt; &#39;24&apos;</text><text start="4.0" dur="1.0">   </text></transcript>"#;
        let cues = parse_transcript(xml);
        assert_eq!(cues.len(), 1);
        assert_eq!(cues[0].start_ms, 1500);
        assert_eq!(cues[0].end_ms, 3750);
        assert_eq!(cues[0].text, "Rust & \"Safe\" <Code> '24'");
    }

    #[test]
    fn formats_vtt_srt_and_plain_text() {
        let t = Transcript {
            lang: "en".into(),
            name: "English".into(),
            cues: vec![
                TranscriptCue {
                    start_ms: 1500,
                    end_ms: 3750,
                    text: "First line".into(),
                },
                TranscriptCue {
                    start_ms: 3_661_005,
                    end_ms: 3_665_000,
                    text: "Second line".into(),
                },
            ],
        };
        let vtt = t.to_vtt();
        assert!(vtt.starts_with("WEBVTT\n\n"));
        assert!(vtt.contains("00:00:01.500 --> 00:00:03.750\nFirst line"));
        assert!(vtt.contains("01:01:01.005 --> 01:01:05.000\nSecond line"));

        let srt = t.to_srt();
        assert!(srt.contains("1\n00:00:01,500 --> 00:00:03,750\nFirst line"));
        assert!(srt.contains("2\n01:01:01,005 --> 01:01:05,000\nSecond line"));

        assert_eq!(t.to_plain_text(), "First line\nSecond line");
    }

    #[test]
    fn to_vtt_prevents_zero_duration_cues() {
        let t = Transcript {
            lang: "en".into(),
            name: "English".into(),
            cues: vec![
                TranscriptCue {
                    start_ms: 1000,
                    end_ms: 1000,
                    text: "First zero".into(),
                },
                TranscriptCue {
                    start_ms: 2500,
                    end_ms: 2500,
                    text: "Second zero".into(),
                },
                TranscriptCue {
                    start_ms: 10000,
                    end_ms: 9000,
                    text: "Last inverted".into(),
                },
            ],
        };
        let vtt = t.to_vtt();
        assert!(vtt.contains("00:00:01.000 --> 00:00:02.500\nFirst zero"));
        assert!(vtt.contains("00:00:02.500 --> 00:00:05.000\nSecond zero"));
        assert!(vtt.contains("00:00:10.000 --> 00:00:12.000\nLast inverted"));

        let srt = t.to_srt();
        assert!(srt.contains("00:00:01,000 --> 00:00:02,500\nFirst zero"));
        assert!(srt.contains("00:00:02,500 --> 00:00:05,000\nSecond zero"));
        assert!(srt.contains("00:00:10,000 --> 00:00:12,000\nLast inverted"));
    }

    #[test]
    fn parses_srv3_xml_with_nested_segments_and_direct_text() {
        let srv3 = r#"<?xml version="1.0" encoding="utf-8" ?>
<timedtext format="3">
<head><pen id="0" /><ws id="0" /></head>
<body>
<p t="1200" d="2300" w="1"><s ac="0">Hello</s><s t="400" ac="0"> &amp; &lt;world&gt;!</s></p>
<p t="4000" d="1500">Direct &quot;line&quot; &#39;2&#39;</p>
<p t="5500" d="500" />
<p t="6000"><s>Zero dur</s></p>
<p w="1">No timestamp</p>
</body>
</timedtext>"#;
        let cues = parse_transcript(srv3);
        assert_eq!(cues.len(), 3);
        assert_eq!(
            cues[0],
            TranscriptCue {
                start_ms: 1200,
                end_ms: 3500,
                text: "Hello & <world>!".into(),
            }
        );
        assert_eq!(
            cues[1],
            TranscriptCue {
                start_ms: 4000,
                end_ms: 5500,
                text: "Direct \"line\" '2'".into(),
            }
        );
        assert_eq!(
            cues[2],
            TranscriptCue {
                start_ms: 6000,
                end_ms: 6000,
                text: "Zero dur".into(),
            }
        );
    }

    #[tokio::test]
    async fn fetch_transcript_falls_back_from_empty_json3_to_vtt_and_srv3() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            for _ in 0..3 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 2048];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let line = req.lines().next().unwrap_or("");
                let body = if line.contains("fmt=json3") {
                    r#"{"events":[]}"#.to_string()
                } else if line.contains("fmt=vtt") {
                    String::new()
                } else {
                    r#"<timedtext format="3"><body><p t="500" d="1000"><s>Fallback ok</s></p></body></timedtext>"#.to_string()
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
        });

        let client = YtClient::new(Default::default()).unwrap();
        let track = CaptionTrack {
            lang: "en".into(),
            name: "English".into(),
            base_url: format!("http://{addr}/api/timedtext?v=dQw4w9WgXcQ&lang=en"),
            url: String::new(),
            auto: false,
            is_translatable: false,
        };
        let tr = client.fetch_transcript(&track, None).await.unwrap();
        assert_eq!(tr.cues.len(), 1);
        assert_eq!(tr.cues[0].text, "Fallback ok");
        assert_eq!(tr.cues[0].start_ms, 500);
        assert_eq!(tr.cues[0].end_ms, 1500);
        srv.await.unwrap();
    }

    #[test]
    fn to_vtt_escapes_special_characters_and_arrows() {
        let t = Transcript {
            lang: "en".into(),
            name: "English".into(),
            cues: vec![
                TranscriptCue {
                    start_ms: 1000,
                    end_ms: 3000,
                    text: "<Music> Vec<u8> a < b && c > d".into(),
                },
                TranscriptCue {
                    start_ms: 4000,
                    end_ms: 6000,
                    text: "a --> b".into(),
                },
            ],
        };
        let vtt = t.to_vtt();
        assert!(vtt.contains("&lt;Music&gt; Vec&lt;u8&gt; a &lt; b &amp;&amp; c &gt; d"));
        assert!(vtt.contains("a --&gt; b"));
        assert!(!vtt.contains("a --> b"));

        let roundtrip = parse_transcript(&vtt);
        assert_eq!(roundtrip.len(), 2);
        assert_eq!(roundtrip[0].text, "<Music> Vec<u8> a < b && c > d");
        assert_eq!(roundtrip[1].text, "a --> b");
    }

    #[test]
    fn parse_webvtt_preserves_repeated_distant_cues_and_multiline_while_deduping_rolling() {
        let vtt = "\
WEBVTT

00:00:01.000 --> 00:00:03.000
[Music]

00:00:05.000 --> 00:00:07.000
- Hello there.
- General Kenobi!

00:00:10.000 --> 00:00:12.000
[Music]

00:00:15.000 --> 00:00:17.000
[Music]

00:00:20.000 --> 00:00:23.000
Rolling line one

00:00:22.000 --> 00:00:25.000
Rolling line one
Rolling line two

00:00:25.000 --> 00:00:25.100
Rolling line two

00:00:25.100 --> 00:00:28.000
Rolling line two
Rolling line three
";
        let cues = parse_transcript(vtt);
        assert_eq!(cues.len(), 7);
        assert_eq!(cues[0].text, "[Music]");
        assert_eq!(cues[1].text, "- Hello there.\n- General Kenobi!");
        assert_eq!(cues[2].text, "[Music]");
        assert_eq!(cues[3].text, "[Music]");
        assert_eq!(cues[4].text, "Rolling line one");
        assert_eq!(cues[5].text, "Rolling line two");
        assert_eq!(cues[6].text, "Rolling line three");
    }
}
