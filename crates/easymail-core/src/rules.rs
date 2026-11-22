//! Message rules (specification §14, §26.5).
//!
//! A rule has conditions (all must match), one action and a position. Rules
//! run only over a clearly defined scope: new messages arriving in the inbox
//! during an incremental sync, or — on explicit request — the cached inbox.
//! Actions are limited to reversible ones (mark read, star, move to a folder);
//! deleting or forwarding by rule is not offered.

use serde::{Deserialize, Serialize};

use crate::{CoreError, CoreResult, ErrorCode};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Field {
    From,
    To,
    Subject,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Op {
    Contains,
    Equals,
    EndsWith,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Condition {
    pub field: Field,
    pub op: Op,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RuleAction {
    MarkRead,
    Star,
    /// Move to a server folder (encoded remote name).
    Move {
        folder: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rule {
    pub id: String,
    pub name: String,
    /// Account the rule belongs to; `None` = all accounts (only for non-move actions).
    #[serde(default)]
    pub account_id: Option<String>,
    pub conditions: Vec<Condition>,
    pub action: RuleAction,
    #[serde(default = "enabled_default")]
    pub enabled: bool,
    #[serde(default)]
    pub order: u32,
}

fn enabled_default() -> bool {
    true
}

/// What a rule looks at (never the body).
#[derive(Debug, Clone, Default)]
pub struct RuleInput<'a> {
    pub account_id: &'a str,
    pub from: &'a str,
    pub to: &'a str,
    pub subject: &'a str,
}

impl Rule {
    /// Reject incomplete or unsafe rules before they are stored.
    pub fn validate(&self) -> CoreResult<()> {
        let bad = |k: &str| Err(CoreError::new_code(ErrorCode::InternalError, k));
        if self.conditions.is_empty() || self.conditions.iter().any(|c| c.value.trim().is_empty()) {
            return bad("rule.condition_required");
        }
        if let RuleAction::Move { folder } = &self.action {
            if folder.trim().is_empty() {
                return bad("rule.folder_required");
            }
            if self.account_id.as_deref().unwrap_or("").is_empty() {
                return bad("rule.account_required"); // folders belong to one account
            }
        }
        Ok(())
    }

    pub fn matches(&self, input: &RuleInput) -> bool {
        if !self.enabled {
            return false;
        }
        if let Some(acc) = &self.account_id
            && !acc.is_empty()
            && acc != input.account_id
        {
            return false;
        }
        self.conditions.iter().all(|c| {
            let hay = match c.field {
                Field::From => input.from,
                Field::To => input.to,
                Field::Subject => input.subject,
            }
            .to_lowercase();
            let needle = c.value.trim().to_lowercase();
            match c.op {
                Op::Contains => hay.contains(&needle),
                Op::Equals => {
                    hay.trim() == needle || crate::outbox::extract_pure_email_address(&hay).to_lowercase() == needle
                }
                Op::EndsWith => {
                    hay.trim().ends_with(&needle)
                        || crate::outbox::extract_pure_email_address(&hay).to_lowercase().ends_with(&needle)
                }
            }
        })
    }
}

/// Actions for one message: every matching rule in order; a move ends the
/// list (the message is no longer in the inbox for later rules).
pub fn actions_for(rules: &[Rule], input: &RuleInput) -> Vec<(String, RuleAction)> {
    let mut sorted: Vec<&Rule> = rules.iter().collect();
    sorted.sort_by_key(|r| r.order);
    let mut out = Vec::new();
    for rule in sorted {
        if rule.matches(input) {
            let is_move = matches!(rule.action, RuleAction::Move { .. });
            if !out.iter().any(|(_, a)| a == &rule.action) {
                out.push((rule.id.clone(), rule.action.clone()));
            }
            if is_move {
                break;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(id: &str, order: u32, field: Field, op: Op, value: &str, action: RuleAction) -> Rule {
        Rule {
            id: id.into(),
            name: id.into(),
            account_id: Some("acc-1".into()),
            conditions: vec![Condition { field, op, value: value.into() }],
            action,
            enabled: true,
            order,
        }
    }

    fn input<'a>(from: &'a str, subject: &'a str) -> RuleInput<'a> {
        RuleInput { account_id: "acc-1", from, to: "jan@seznam.cz", subject }
    }

    #[test]
    fn conditions_match_case_insensitively_and_by_address() {
        let r = rule("r", 1, Field::From, Op::Equals, "banka@firma.cz", RuleAction::Star);
        assert!(r.matches(&input("Banka <BANKA@firma.cz>", "x")));
        assert!(!r.matches(&input("Jiná <jina@firma.cz>", "x")));
        let d = rule("d", 1, Field::From, Op::EndsWith, "@firma.cz", RuleAction::Star);
        assert!(d.matches(&input("Eva <eva@firma.cz>", "x")));
        let s = rule("s", 1, Field::Subject, Op::Contains, "faktura", RuleAction::MarkRead);
        assert!(s.matches(&input("a@b.cz", "Vaše FAKTURA č. 5")));
        let mut other_account = s.clone();
        other_account.account_id = Some("acc-2".into());
        assert!(!other_account.matches(&input("a@b.cz", "faktura")));
        let mut off = s.clone();
        off.enabled = false;
        assert!(!off.matches(&input("a@b.cz", "faktura")));
    }

    #[test]
    fn rules_run_in_order_and_stop_after_a_move() {
        let rules = vec![
            rule("move", 2, Field::Subject, Op::Contains, "faktura", RuleAction::Move { folder: "Finance".into() }),
            rule("read", 1, Field::Subject, Op::Contains, "faktura", RuleAction::MarkRead),
            rule("star", 3, Field::Subject, Op::Contains, "faktura", RuleAction::Star),
        ];
        let acts: Vec<String> =
            actions_for(&rules, &input("a@b.cz", "faktura")).into_iter().map(|(id, _)| id).collect();
        assert_eq!(acts, vec!["read", "move"], "star comes after the move and is not applied");
    }

    #[test]
    fn invalid_rules_are_rejected() {
        let mut r = rule("r", 1, Field::From, Op::Contains, "  ", RuleAction::Star);
        assert!(r.validate().is_err());
        r.conditions[0].value = "x".into();
        r.validate().unwrap();
        r.action = RuleAction::Move { folder: "".into() };
        assert!(r.validate().is_err());
        r.action = RuleAction::Move { folder: "Archiv".into() };
        r.account_id = None;
        assert_eq!(r.validate().unwrap_err().message_key, "rule.account_required");
        let json =
            serde_json::to_string(&rule("j", 1, Field::To, Op::Contains, "x", RuleAction::Move { folder: "A".into() }))
                .unwrap();
        assert!(json.contains("\"type\":\"move\"") && json.contains("\"field\":\"to\""));
    }
}
