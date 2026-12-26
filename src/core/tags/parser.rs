//! Tag template parser (`<Tag>` and `<Tag:param1:param2>`).

use super::{
    AudioMetaField, ImgMetaField, SizeUnit, TagRequirements, TagTemplate, TemplatePart, TimeField,
    TimeSource,
};

pub(super) fn parse_template(input: &str) -> TagTemplate {
    let mut parts = Vec::new();
    let mut req = TagRequirements::default();
    let mut cursor = 0usize;
    let mut lit_start = 0usize;
    let mut tag_ordinal = 0u64;

    while let Some(rel_open) = input.get(cursor..).and_then(|s| s.find('<')) {
        let open_idx = cursor + rel_open;
        let Some(rel_end) = input.get(open_idx + 1..).and_then(|s| s.find('>')) else {
            break;
        };
        let close_idx = open_idx + 1 + rel_end;
        let inner = input.get(open_idx + 1..close_idx).unwrap_or("");

        let Some((part, part_req)) = parse_tag_inner(inner, tag_ordinal) else {
            cursor = open_idx + 1;
            continue;
        };

        if open_idx > lit_start
            && let Some(lit) = input.get(lit_start..open_idx)
        {
            parts.push(TemplatePart::Literal(lit.into()));
        }
        req.merge(part_req);
        parts.push(part);
        tag_ordinal = tag_ordinal.wrapping_add(1);
        cursor = close_idx + 1;
        lit_start = cursor;
    }

    if lit_start < input.len()
        && let Some(tail) = input.get(lit_start..)
    {
        parts.push(TemplatePart::Literal(tail.into()));
    }

    TagTemplate {
        parts,
        requirements: req,
    }
}

fn parse_tag_inner(inner: &str, ordinal: u64) -> Option<(TemplatePart, TagRequirements)> {
    let mut segs = inner.split(':');
    let raw_name = segs.next()?.trim();
    if raw_name.is_empty() {
        return None;
    }
    let name = raw_name.to_ascii_lowercase();
    let params: Vec<&str> = segs.map(str::trim).collect();

    if let Some(res) = parse_time_or_meta_tag(&name, &params) {
        return Some(res);
    }
    if let Some(res) = parse_extended_tag(&name, &params, ordinal) {
        return Some(res);
    }
    let part = parse_basic_tag(&name, &params)?;
    Some((part, TagRequirements::default()))
}

fn parse_basic_tag(name: &str, params: &[&str]) -> Option<TemplatePart> {
    match name {
        "name" => Some(TemplatePart::Name),
        "ext" => Some(TemplatePart::Ext),
        "inc nr" | "inc nrdir" => Some(parse_inc_nr_tag(name, params)),
        "dec nr" | "dec nrdir" => Some(parse_dec_nr_tag(name, params)),
        "inc alpha" | "inc alphadir" => Some(parse_inc_alpha_tag(name, params)),
        "dirname" => Some(TemplatePart::DirName {
            level: parse_positive_usize(params.first()),
        }),
        "word" => Some(TemplatePart::Word {
            index: parse_positive_usize(params.first()),
        }),
        "rword" => Some(TemplatePart::RWord {
            index: parse_positive_usize(params.first()),
        }),
        "substr" => Some(TemplatePart::Substr {
            pos: params.first().and_then(|s| s.parse().ok()).unwrap_or(1),
            len: params
                .get(1)
                .and_then(|s| s.parse().ok())
                .unwrap_or(usize::MAX),
        }),
        _ => None,
    }
}

fn parse_extended_tag(
    name: &str,
    params: &[&str],
    ordinal: u64,
) -> Option<(TemplatePart, TagRequirements)> {
    let mut req = TagRequirements::default();
    let part = match name {
        "filesize" => TemplatePart::FileSize(parse_size_unit(params.first())),
        "checksum" | "hash" | "sha256" => {
            req.needs_hash = true;
            TemplatePart::ChecksumSha256 {
                len: parse_hash_len(name, params),
            }
        }
        "rand" => TemplatePart::RandDigits {
            len: params
                .first()
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(6)
                .clamp(1, 32),
            salt: ordinal,
        },
        "randalpha" => TemplatePart::RandAlpha {
            len: params
                .first()
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(6)
                .clamp(1, 32),
            uppercase: !params
                .get(1)
                .is_some_and(|p| p.eq_ignore_ascii_case("lower") || p.eq_ignore_ascii_case("l")),
            salt: ordinal,
        },
        "csv" => {
            req.needs_csv = true;
            TemplatePart::CsvCol {
                col: parse_positive_usize(params.first()),
            }
        }
        _ => return None,
    };
    Some((part, req))
}

fn parse_size_unit(param: Option<&&str>) -> SizeUnit {
    match param.map(|s| s.to_ascii_lowercase()).as_deref() {
        Some("kb" | "k") => SizeUnit::Kb,
        Some("mb" | "m") => SizeUnit::Mb,
        _ => SizeUnit::Bytes,
    }
}

fn parse_hash_len(name: &str, params: &[&str]) -> usize {
    let raw = if name == "sha256" {
        params.first()
    } else if params
        .first()
        .is_some_and(|p| p.eq_ignore_ascii_case("sha256"))
    {
        params.get(1)
    } else {
        params.first()
    };
    raw.and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(64)
        .clamp(1, 64)
}

fn parse_inc_nr_tag(name: &str, params: &[&str]) -> TemplatePart {
    TemplatePart::IncNr {
        start: params.first().and_then(|s| s.parse().ok()).unwrap_or(1),
        step: params.get(1).and_then(|s| s.parse().ok()).unwrap_or(1),
        pad: params.get(2).and_then(|s| s.parse().ok()).unwrap_or(1),
        reset_per_dir: name == "inc nrdir" || is_dir_reset_flag(params.get(3)),
    }
}

fn parse_dec_nr_tag(name: &str, params: &[&str]) -> TemplatePart {
    TemplatePart::DecNr {
        start: params.first().and_then(|s| s.parse().ok()).unwrap_or(100),
        step: params.get(1).and_then(|s| s.parse().ok()).unwrap_or(1),
        pad: params.get(2).and_then(|s| s.parse().ok()).unwrap_or(1),
        reset_per_dir: name == "dec nrdir" || is_dir_reset_flag(params.get(3)),
    }
}

fn parse_inc_alpha_tag(name: &str, params: &[&str]) -> TemplatePart {
    let (start_index, uppercase) = params
        .first()
        .and_then(|s| parse_alpha_seed(s))
        .unwrap_or((0, false));
    TemplatePart::IncAlpha {
        start_index,
        step: parse_positive_usize(params.get(1)),
        uppercase,
        reset_per_dir: name == "inc alphadir" || is_dir_reset_flag(params.get(2)),
    }
}

fn parse_positive_usize(param: Option<&&str>) -> usize {
    param
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|&v| v > 0)
        .unwrap_or(1)
}

fn is_dir_reset_flag(param: Option<&&str>) -> bool {
    param.is_some_and(|s| s.eq_ignore_ascii_case("dir") || s.eq_ignore_ascii_case("true"))
}

fn parse_time_or_meta_tag(name: &str, params: &[&str]) -> Option<(TemplatePart, TagRequirements)> {
    let field = match name {
        "year" | "year modified" | "year created" | "now year" => TimeField::Year,
        "month" | "month modified" | "month created" | "now month" => TimeField::Month,
        "day" | "day modified" | "day created" | "now day" => TimeField::Day,
        "hour" | "hour modified" | "hour created" | "now hour" => TimeField::Hour,
        "min" | "min modified" | "min created" | "now min" => TimeField::Min,
        "sec" | "sec modified" | "sec created" | "now sec" => TimeField::Sec,
        _ => return parse_media_meta_tag(name),
    };
    let src = resolve_time_source(name, params);
    let mut req = TagRequirements::default();
    if src == TimeSource::Now {
        req.needs_now = true;
    } else {
        req.needs_time = true;
    }
    Some((TemplatePart::Time(field, src), req))
}

fn parse_media_meta_tag(name: &str) -> Option<(TemplatePart, TagRequirements)> {
    let field = match name {
        "img year" => ImgMetaField::Year,
        "img month" => ImgMetaField::Month,
        "img day" => ImgMetaField::Day,
        "img hour" => ImgMetaField::Hour,
        "img min" => ImgMetaField::Min,
        "img sec" => ImgMetaField::Sec,
        "img cameramake" => ImgMetaField::CameraMake,
        "img cameramodel" => ImgMetaField::CameraModel,
        _ => return parse_audio_meta_tag(name),
    };
    let req = TagRequirements {
        needs_exif: true,
        ..TagRequirements::default()
    };
    Some((TemplatePart::ImgMeta(field), req))
}

fn parse_audio_meta_tag(name: &str) -> Option<(TemplatePart, TagRequirements)> {
    let field = match name {
        "audio artist" => AudioMetaField::Artist,
        "audio title" => AudioMetaField::Title,
        "audio album" => AudioMetaField::Album,
        "audio track" => AudioMetaField::Track,
        _ => return None,
    };
    let req = TagRequirements {
        needs_audio: true,
        ..TagRequirements::default()
    };
    Some((TemplatePart::AudioMeta(field), req))
}

fn resolve_time_source(name: &str, params: &[&str]) -> TimeSource {
    if name.starts_with("now ")
        || params
            .first()
            .is_some_and(|p| p.eq_ignore_ascii_case("now"))
    {
        TimeSource::Now
    } else if name.ends_with("created")
        || params
            .first()
            .is_some_and(|p| p.eq_ignore_ascii_case("created") || p.eq_ignore_ascii_case("c"))
    {
        TimeSource::Created
    } else {
        TimeSource::Modified
    }
}

/// Parses an alphabetical seed like `"a"` -> `(0, false)`, `"Z"` -> `(25, true)`, `"aa"` -> `(26, false)`.
fn parse_alpha_seed(seed: &str) -> Option<(usize, bool)> {
    let trimmed = seed.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_alphabetic()) {
        return None;
    }
    let uppercase = trimmed
        .bytes()
        .next()
        .is_some_and(|b| b.is_ascii_uppercase());
    let mut acc: usize = 0;
    for b in trimmed.bytes() {
        let digit = usize::from(b.to_ascii_lowercase() - b'a') + 1;
        acc = acc.checked_mul(26)?.checked_add(digit)?;
    }
    Some((acc.saturating_sub(1), uppercase))
}
