//! Shadow checks, precision, and promotion proposals.
//! The tool records a proposal. It never rewrites the config, and a proposal
//! that would change the gate or the escalation rules is marked for a person.

use crate::config::CheckCfg;
use crate::gate::{judge, noise_band, Compared, GateInput, Verdict};
use crate::model::{Finding, Proposal, SCHEMA_PROPOSAL};

#[derive(Debug, Clone, PartialEq)]
pub struct CheckStat {
    pub check: String,
    pub confirmed: u32,
    pub refuted: u32,
    pub held: u32,
    pub regressed: u32,
    pub precision: Option<f64>,
}

pub fn stats(findings: &[Finding]) -> Vec<CheckStat> {
    let mut grouped: Vec<CheckStat> = Vec::new();
    for finding in findings {
        let key = if finding.check.is_empty() {
            finding.rule.as_str()
        } else {
            finding.check.as_str()
        };
        if key.is_empty() {
            continue;
        }
        if let Some(stat) = grouped.iter_mut().find(|stat| stat.check == key) {
            add(stat, finding);
        } else {
            let mut stat = CheckStat {
                check: key.to_string(),
                confirmed: 0,
                refuted: 0,
                held: 0,
                regressed: 0,
                precision: None,
            };
            add(&mut stat, finding);
            grouped.push(stat);
        }
    }
    for stat in &mut grouped {
        let samples = stat.confirmed + stat.refuted;
        if samples > 0 {
            stat.precision = Some(f64::from(stat.confirmed) / f64::from(samples));
        }
    }
    grouped
}

fn add(stat: &mut CheckStat, finding: &Finding) {
    match finding.verdict.as_str() {
        "confirmed" => stat.confirmed += 1,
        "refuted" => stat.refuted += 1,
        _ => {}
    }
    if finding.status == "fixed" {
        stat.held = stat.held.saturating_add(finding.held);
    }
    if finding.status == "regressed" {
        stat.regressed += 1;
    }
}

pub fn proposals(stats: &[CheckStat], checks: &[CheckCfg]) -> Vec<Proposal> {
    let mut out = Vec::new();
    for stat in stats {
        let check = checks.iter().find(|check| check.id == stat.check);
        let mode = check.map(|check| check.mode.as_str()).unwrap_or("active");
        let gates = check.map(|check| check.gates).unwrap_or(false);
        let samples = stat.confirmed + stat.refuted;
        let precision = stat.precision.unwrap_or(0.0);
        if mode == "shadow" && samples >= 5 && precision >= 0.8 && stat.regressed == 0 {
            out.push(proposal(
                stat,
                "promote",
                gates,
                "precision held across the log",
            ));
        } else if mode == "active" && samples >= 5 && precision < 0.5 {
            out.push(proposal(
                stat,
                "demote",
                gates,
                "precision fell below one half",
            ));
        }
    }
    out
}

fn proposal(stat: &CheckStat, action: &str, gates: bool, reason: &str) -> Proposal {
    // A check that feeds the gate is never applied by this tool.
    let escalate = gates;
    Proposal {
        schema: SCHEMA_PROPOSAL.to_string(),
        check: stat.check.clone(),
        action: action.to_string(),
        escalate,
        apply: false,
        reason: if escalate {
            format!("{reason}; escalated because it changes the gate")
        } else {
            reason.to_string()
        },
    }
}

#[derive(Debug, Clone)]
pub struct HistMetric {
    pub id: String,
    pub axis: String,
    pub higher: bool,
    pub counted: bool,
    pub quality_check: bool,
    pub base: f64,
    pub head: f64,
    pub spread: f64,
    pub tolerance: f64,
}

/// Replay a noise-percent edit through the same gate. Widening a band so a
/// real regression becomes allowed is a fail. Tightening so a within-band
/// regression is caught is a pass. No change in verdicts cannot be judged.
pub fn replay_percent(pairs: &[Vec<HistMetric>], old_percent: f64, new_percent: f64) -> Verdict {
    let mut loosened = 0_u32;
    let mut tightened = 0_u32;
    for pair in pairs {
        let before = judge_pair(pair, old_percent);
        let after = judge_pair(pair, new_percent);
        match (before.name(), after.name()) {
            ("fail", "pass") | ("fail", "cannot_judge") | ("cannot_judge", "pass") => loosened += 1,
            ("pass", "fail") | ("cannot_judge", "fail") => tightened += 1,
            _ => {}
        }
    }
    judge(&GateInput {
        same_machine: true,
        metrics: vec![
            count_metric("loosened_pairs", "anti_fragility", false, loosened),
            count_metric("tightened_pairs", "quality", true, tightened),
        ],
    })
}

fn judge_pair(pair: &[HistMetric], percent: f64) -> Verdict {
    let metrics = pair
        .iter()
        .map(|metric| {
            let base_band = noise_band(
                metric.spread,
                metric.base,
                metric.tolerance,
                percent,
                metric.counted,
            );
            // Match engine::compare_metrics: percent applies only to the baseline;
            // the head contributes only its spread and tolerance.
            let head_band = if metric.counted {
                0.0
            } else {
                metric.spread.max(metric.tolerance).max(0.0)
            };
            Compared {
                id: metric.id.clone(),
                axis: metric.axis.clone(),
                higher: metric.higher,
                quality_check: metric.quality_check,
                shadow: false,
                base: Some(metric.base),
                head: Some(metric.head),
                base_band,
                head_band,
                noisy: false,
                base_src: "measured".into(),
                head_src: "measured".into(),
            }
        })
        .collect();
    judge(&GateInput {
        same_machine: true,
        metrics,
    })
}

fn count_metric(id: &str, axis: &str, higher: bool, value: u32) -> Compared {
    Compared {
        id: id.to_string(),
        axis: axis.to_string(),
        higher,
        quality_check: false,
        shadow: false,
        base: Some(0.0),
        head: Some(f64::from(value)),
        base_band: 0.0,
        head_band: 0.0,
        noisy: false,
        base_src: "measured".into(),
        head_src: "measured".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::{proposals, replay_percent, stats, HistMetric};
    use crate::config::CheckCfg;
    use crate::gate::Verdict;
    use crate::model::Finding;
    use std::collections::BTreeMap;

    fn finding(check: &str, verdict: &str, status: &str) -> Finding {
        Finding {
            schema: crate::model::SCHEMA_FINDING.into(),
            audit_type: "software".into(),
            id: format!("{check}-{verdict}-{status}"),
            fp: "fp".into(),
            rule: check.into(),
            check: check.into(),
            path: "a.rs".into(),
            line: 1,
            severity: "low".into(),
            verdict: verdict.into(),
            status: status.into(),
            axes: BTreeMap::new(),
            metric: "m".into(),
            predicted: "0".into(),
            repro: "true".into(),
            route: "none".into(),
            seen: Vec::new(),
            fix: None,
            held: 0,
            waiver: None,
            shadow: false,
        }
    }

    fn check(id: &str, mode: &str, gates: bool) -> CheckCfg {
        CheckCfg {
            id: id.into(),
            mode: mode.into(),
            axis: "quality".into(),
            tier: 0,
            kind: "scan".into(),
            command: Vec::new(),
            scan: id.into(),
            file: String::new(),
            parse: crate::config::ParseCfg::default(),
            rule: id.into(),
            gates,
            optional: false,
            scope: String::new(),
            exclusive: None,
        }
    }

    #[test]
    fn promotion_of_a_gating_check_escalates_and_does_not_apply() {
        let mut findings = Vec::new();
        for _ in 0..5 {
            findings.push(finding("shadowed", "confirmed", "open"));
        }
        let stats = stats(&findings);
        let proposals = proposals(&stats, &[check("shadowed", "shadow", true)]);
        assert_eq!(proposals.len(), 1);
        assert!(proposals[0].escalate);
        assert!(!proposals[0].apply);
    }

    #[test]
    fn widening_the_band_fails_replay() {
        let pair = vec![
            HistMetric {
                id: "lat".into(),
                axis: "speed".into(),
                higher: false,
                counted: false,
                quality_check: false,
                base: 100.0,
                head: 110.0,
                spread: 0.0,
                tolerance: 0.0,
            },
            HistMetric {
                id: "ops".into(),
                axis: "performance".into(),
                higher: true,
                counted: false,
                quality_check: false,
                base: 100.0,
                head: 140.0,
                spread: 0.0,
                tolerance: 0.0,
            },
        ];
        let verdict = replay_percent(&[pair], 5.0, 20.0);
        assert!(matches!(verdict, Verdict::Fail { .. }), "{verdict:?}");
    }

    #[test]
    fn replay_uses_baseline_percent_not_head_percent() {
        // 5% of baseline 100.0 is 5.0, so head 105.2 is a regression at 5%.
        // Widening to 6% (band 6.0) turns that Fail into Pass and must fail replay.
        let pair = vec![
            HistMetric {
                id: "lat".into(),
                axis: "speed".into(),
                higher: false,
                counted: false,
                quality_check: false,
                base: 100.0,
                head: 105.2,
                spread: 0.0,
                tolerance: 0.0,
            },
            HistMetric {
                id: "ops".into(),
                axis: "performance".into(),
                higher: true,
                counted: false,
                quality_check: false,
                base: 100.0,
                head: 140.0,
                spread: 0.0,
                tolerance: 0.0,
            },
        ];
        let verdict = replay_percent(&[pair], 5.0, 6.0);
        assert!(matches!(verdict, Verdict::Fail { .. }), "{verdict:?}");
    }
}
