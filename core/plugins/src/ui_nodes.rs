use serde::{Deserialize, Serialize};

pub const MAX_UI_NODE_DEPTH: usize = 6;
pub const MAX_UI_NODES_PER_SLOT: usize = 64;

pub const ALLOWED_UI_SLOTS: &[&str] = &[
    "library.toolbar",
    "game.actions",
    "game.diagnostics",
    "lobby.panel",
    "settings.tab",
    "overlay.actions",
    "overlay.widgets",
    "overlay.notifications",
];

pub fn is_allowed_ui_slot(slot: &str) -> bool {
    ALLOWED_UI_SLOTS.contains(&slot)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UiOption {
    pub value: String,
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UiKvItem {
    pub key: String,
    pub value: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum UiNode {
    Group {
        id: String,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        direction: Option<String>,
        #[serde(default)]
        children: Vec<UiNode>,
    },
    Text {
        id: String,
        text: String,
        #[serde(default)]
        muted: bool,
    },
    Badge {
        id: String,
        label: String,
        #[serde(default)]
        tone: Option<String>,
    },
    Button {
        id: String,
        label: String,
        action_id: String,
        #[serde(default)]
        variant: Option<String>,
        #[serde(default)]
        disabled: bool,
    },
    Toggle {
        id: String,
        label: String,
        action_id: String,
        #[serde(default)]
        checked: bool,
    },
    Input {
        id: String,
        label: String,
        #[serde(default)]
        value: String,
        #[serde(default)]
        placeholder: Option<String>,
    },
    Select {
        id: String,
        label: String,
        action_id: String,
        #[serde(default)]
        value: String,
        #[serde(default)]
        options: Vec<UiOption>,
    },
    Progress {
        id: String,
        label: String,
        value: u32,
        #[serde(default = "default_hundred")]
        max: u32,
    },
    KvList {
        id: String,
        #[serde(default)]
        items: Vec<UiKvItem>,
    },
}

fn default_hundred() -> u32 {
    100
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PluginSlotContribution {
    pub plugin_id: String,
    pub plugin_name: String,
    pub slot: String,
    pub nodes: Vec<UiNode>,
}

fn clean_text(raw: &str, max_chars: usize) -> String {
    raw.chars()
        .filter(|c| !c.is_control() || *c == ' ')
        .take(max_chars)
        .collect::<String>()
        .trim()
        .to_string()
}

fn clean_id(raw: &str) -> Result<String, String> {
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        .take(64)
        .collect();
    if cleaned.is_empty() {
        return Err("UiNode.id не может быть пустым".to_string());
    }
    Ok(cleaned)
}

pub fn sanitize_ui_nodes(nodes: Vec<UiNode>) -> Result<Vec<UiNode>, String> {
    let mut counter = 0usize;
    let mut out = Vec::with_capacity(nodes.len());
    for node in nodes {
        out.push(sanitize_node(node, 0, &mut counter)?);
    }
    Ok(out)
}

fn sanitize_node(node: UiNode, depth: usize, counter: &mut usize) -> Result<UiNode, String> {
    if depth > MAX_UI_NODE_DEPTH {
        return Err("Превышена максимальная вложенность UiNode".to_string());
    }
    *counter += 1;
    if *counter > MAX_UI_NODES_PER_SLOT {
        return Err(format!(
            "Превышен лимит UiNode в слоте ({MAX_UI_NODES_PER_SLOT})"
        ));
    }
    Ok(match node {
        UiNode::Group {
            id,
            title,
            direction,
            children,
        } => {
            let mut clean_children = Vec::with_capacity(children.len());
            for ch in children {
                clean_children.push(sanitize_node(ch, depth + 1, counter)?);
            }
            UiNode::Group {
                id: clean_id(&id)?,
                title: title.map(|t| clean_text(&t, 96)),
                direction: match direction.as_deref() {
                    Some("row") => Some("row".to_string()),
                    _ => Some("column".to_string()),
                },
                children: clean_children,
            }
        }
        UiNode::Text { id, text, muted } => UiNode::Text {
            id: clean_id(&id)?,
            text: clean_text(&text, 256),
            muted,
        },
        UiNode::Badge { id, label, tone } => UiNode::Badge {
            id: clean_id(&id)?,
            label: clean_text(&label, 48),
            tone: match tone.as_deref() {
                Some("ok") | Some("warn") | Some("err") | Some("accent") => tone,
                _ => None,
            },
        },
        UiNode::Button {
            id,
            label,
            action_id,
            variant,
            disabled,
        } => UiNode::Button {
            id: clean_id(&id)?,
            label: clean_text(&label, 64),
            action_id: clean_id(&action_id)?,
            variant: match variant.as_deref() {
                Some("primary") | Some("danger") => variant,
                _ => Some("secondary".to_string()),
            },
            disabled,
        },
        UiNode::Toggle {
            id,
            label,
            action_id,
            checked,
        } => UiNode::Toggle {
            id: clean_id(&id)?,
            label: clean_text(&label, 80),
            action_id: clean_id(&action_id)?,
            checked,
        },
        UiNode::Input {
            id,
            label,
            value,
            placeholder,
        } => UiNode::Input {
            id: clean_id(&id)?,
            label: clean_text(&label, 64),
            value: clean_text(&value, 160),
            placeholder: placeholder.map(|p| clean_text(&p, 96)),
        },
        UiNode::Select {
            id,
            label,
            action_id,
            value,
            options,
        } => UiNode::Select {
            id: clean_id(&id)?,
            label: clean_text(&label, 64),
            action_id: clean_id(&action_id)?,
            value: clean_text(&value, 64),
            options: options
                .into_iter()
                .take(32)
                .map(|o| UiOption {
                    value: clean_text(&o.value, 64),
                    label: clean_text(&o.label, 64),
                })
                .collect(),
        },
        UiNode::Progress {
            id,
            label,
            value,
            max,
        } => {
            let safe_max = max.max(1);
            UiNode::Progress {
                id: clean_id(&id)?,
                label: clean_text(&label, 80),
                value: value.min(safe_max),
                max: safe_max,
            }
        }
        UiNode::KvList { id, items } => UiNode::KvList {
            id: clean_id(&id)?,
            items: items
                .into_iter()
                .take(24)
                .map(|kv| UiKvItem {
                    key: clean_text(&kv.key, 48),
                    value: clean_text(&kv.value, 128),
                })
                .collect(),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_ui_nodes_and_enforces_limits() {
        let ok = vec![UiNode::Group {
            id: "g1".to_string(),
            title: Some("Tools\n\x07".to_string()),
            direction: Some("row".to_string()),
            children: vec![UiNode::Button {
                id: "b1".to_string(),
                label: "Run".to_string(),
                action_id: "do_run".to_string(),
                variant: Some("primary".to_string()),
                disabled: false,
            }],
        }];
        let clean = sanitize_ui_nodes(ok).unwrap();
        assert_eq!(clean.len(), 1);
        let too_many: Vec<UiNode> = (0..70)
            .map(|i| UiNode::Text {
                id: format!("t{i}"),
                text: "x".to_string(),
                muted: false,
            })
            .collect();
        assert!(sanitize_ui_nodes(too_many).is_err());
    }
}
