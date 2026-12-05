use chrono::Local;
use serde::{Deserialize, Serialize};

/// Dynamic folder naming context used to resolve templates like `{date}_{project}/{cam}_{roll}`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NamingContext {
    pub project: String,
    pub day: String,
    pub cam: String,
    pub roll: String,
    pub card_label: String,
    pub sequence: u32,
    pub date_yyyymmdd: String,
}

impl Default for NamingContext {
    fn default() -> Self {
        Self {
            project: "Untitled_Project".to_string(),
            day: "Day01".to_string(),
            cam: "CamA".to_string(),
            roll: "A001".to_string(),
            card_label: "CARD".to_string(),
            sequence: 1,
            date_yyyymmdd: Local::now().format("%Y%m%d").to_string(),
        }
    }
}

/// Resolves a dynamic path template into a safe relative subfolder path (forward-slash normalized).
pub fn resolve_naming_template(template: &str, ctx: &NamingContext) -> String {
    let trimmed = template.trim();
    if trimmed.is_empty() {
        return sanitize_segment(&ctx.roll);
    }

    let replaced = trimmed
        .replace("{date}", &sanitize_segment(&ctx.date_yyyymmdd))
        .replace("{project}", &sanitize_segment(&ctx.project))
        .replace("{day}", &sanitize_segment(&ctx.day))
        .replace("{cam}", &sanitize_segment(&ctx.cam))
        .replace("{roll}", &sanitize_segment(&ctx.roll))
        .replace("{card_label}", &sanitize_segment(&ctx.card_label))
        .replace("{seq}", &format!("{:03}", ctx.sequence));

    replaced
        .split(['/', '\\'])
        .map(sanitize_segment)
        .filter(|seg| !seg.is_empty() && seg != "." && seg != "..")
        .collect::<Vec<_>>()
        .join("/")
}

fn sanitize_segment(raw: &str) -> String {
    let forbidden = ['<', '>', ':', '"', '/', '\\', '|', '?', '*'];
    let out: String = raw
        .trim()
        .chars()
        .map(|c| {
            if forbidden.contains(&c) || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    out.trim_matches('.').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_tokens_and_blocks_path_traversal() {
        let ctx = NamingContext {
            project: "TVC:Summer*2026".to_string(),
            day: "D02".to_string(),
            cam: "A-Cam".to_string(),
            roll: "A003".to_string(),
            card_label: "SONY_CFX".to_string(),
            sequence: 5,
            date_yyyymmdd: "20261201".to_string(),
        };

        let rel = resolve_naming_template("../{date}_{project}/{day}/{cam}_{roll}_{seq}", &ctx);
        assert_eq!(rel, "20261201_TVC_Summer_2026/D02/A-Cam_A003_005");
    }
}
