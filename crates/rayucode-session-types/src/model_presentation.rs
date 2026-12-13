use serde::{Deserialize, Serialize};

pub const MODEL_ROUTE_PRESENTATION_CAPABILITY: &str = "model_route_presentation";

/// Display-only metadata. Selection always uses the enclosing route's identity.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModelRoutePresentation {
    pub label: String,
    pub detail: String,
}

impl ModelRoutePresentation {
    pub fn rayu(model: &str, label: Option<&str>, detail: &str) -> Self {
        let id = model.strip_prefix("rayu:").unwrap_or(model);
        let label = label
            .map(single_line)
            .filter(|label| !label.is_empty() && !label.eq_ignore_ascii_case(id))
            .unwrap_or_else(|| {
                id.split(['-', '_'])
                    .filter(|part| !part.is_empty())
                    .map(|part| {
                        let mut chars = part.chars();
                        let first = chars.next().unwrap_or_default().to_ascii_uppercase();
                        format!("{first}{}", chars.as_str())
                    })
                    .collect::<Vec<_>>()
                    .join(" ")
            });
        Self {
            label,
            detail: single_line(detail),
        }
    }

    /// The old Rayu engine inserted an exact marker before the optional label.
    /// Details from other producers need no parsing.
    pub fn from_legacy_rayu(model: &str, detail: &str) -> Self {
        let mut fields: Vec<_> = detail.split(" · ").collect();
        let Some(marker) = fields
            .iter()
            .position(|field| *field == "rayu-hosted" || field.starts_with("rayu-hosted ("))
        else {
            return Self::rayu(model, None, detail);
        };
        let status = fields[marker].strip_prefix("rayu-hosted ").unwrap_or("");
        fields.remove(marker);
        let mut label = None;
        let mut label_status = "";
        if status.is_empty()
            && let Some(field) = fields.get(marker).copied()
        {
            let (name, suffix) = field
                .rsplit_once(" (")
                .filter(|(_, suffix)| {
                    [
                        "no permission",
                        "access request pending",
                        "accept Terms",
                        "visible,",
                    ]
                    .iter()
                    .any(|prefix| suffix.starts_with(prefix))
                })
                .unwrap_or((field, ""));
            let context = name
                .strip_suffix(" ctx")
                .is_some_and(|n| n.starts_with(|ch: char| ch.is_ascii_digit()));
            if !context && name != "no tools" {
                label = Some(name);
                label_status = suffix;
                fields.remove(marker);
            }
        }
        let mut detail = fields.join(" · ");
        if !status.is_empty() {
            if !detail.is_empty() {
                detail.push(' ');
            }
            detail.push_str(status);
        } else if !label_status.is_empty() {
            if !detail.is_empty() {
                detail.push(' ');
            }
            detail.push('(');
            detail.push_str(label_status);
        }
        Self::rayu(model, label, &detail)
    }
}

fn single_line(text: &str) -> String {
    text.split(|ch: char| ch.is_whitespace() || ch.is_control())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::ModelRoutePresentation;

    #[test]
    fn presentation_falls_back_to_readable_public_id() {
        let presentation = ModelRoutePresentation::rayu("qwen4-max", Some("qwen4-max"), "1M ctx");
        assert_eq!(presentation.label, "Qwen4 Max");
        assert_eq!(presentation.detail, "1M ctx");
    }

    #[test]
    fn legacy_display_keeps_label_qualifiers_and_access_status() {
        let presentation = ModelRoutePresentation::from_legacy_rayu(
            "rayu-code-one",
            "Credits x3 · rayu-hosted · Rayu Code One (Preview) (no permission — contact RayuCode team)",
        );
        assert_eq!(presentation.label, "Rayu Code One (Preview)");
        assert_eq!(
            presentation.detail,
            "Credits x3 (no permission — contact RayuCode team)"
        );
        let unlabeled = ModelRoutePresentation::from_legacy_rayu(
            "qwen4-max",
            "Credits x6 · rayu-hosted · 1M ctx · no tools",
        );
        assert_eq!(unlabeled.label, "Qwen4 Max");
        assert_eq!(unlabeled.detail, "Credits x6 · 1M ctx · no tools");
    }
}
