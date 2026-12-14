//! Clocked tests on a private copy: set, tick, expect.

use std::collections::VecDeque;

use bw_core::{Circuit, ComponentId, ComponentKind};
use bw_proto::{BenchStep, ErrorInfo};
use serde::Serialize;

use crate::error::{invalid, shown, too_large};
use crate::names::Names;
use crate::probe::Probe;
use crate::sim::{Deadline, TestLimits, explain_sim, start};
use crate::table::find_switch;
use crate::{Answer, count};

/// Steps shown before a wrong one.
const HISTORY: usize = 12;

/// What a bench found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BenchResult {
    pub passed: bool,
    /// Steps carried out (all of them if it passed).
    pub steps: usize,
    /// Simulation ticks passed.
    pub ticks: u64,
    /// Values compared.
    pub checked: usize,
    /// The first step with wrong values (1-based).
    pub failed_step: Option<usize>,
    pub wrong: Vec<WrongValue>,
    /// Everything named in an `expect` step.
    pub signals: Vec<String>,
    /// The last steps, oldest first.
    pub history: Vec<Moment>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WrongValue {
    pub signal: String,
    pub expected: String,
    pub got: String,
}

/// One step and the signals after it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Moment {
    /// 1-based; 0 is the start.
    pub step: usize,
    /// `set A on`, `tick 3`.
    pub action: String,
    /// Ticks since the start.
    pub tick: u64,
    /// In the order of [`BenchResult::signals`].
    pub values: Vec<String>,
}

enum Step<'s> {
    Set(ComponentId, bool),
    Tick(u32),
    /// Signal index and expected value.
    Expect(Vec<(usize, &'s str)>),
}

fn is_timed(names: &Names<'_>, target: &str) -> bool {
    let kind = names.component(target).ok().and_then(|id| names.circuit().component(id)).map(|c| c.kind);
    matches!(kind, Some(ComponentKind::Clock { .. } | ComponentKind::SeqGen { .. }))
}

/// Says which step an error belongs to.
fn at(i: usize, e: ErrorInfo) -> ErrorInfo {
    ErrorInfo { message: format!("step {}: {}", i + 1, e.message), ..e }
}

/// Looks everything up before anything runs: the signals that are tested,
/// and the steps.
fn prepare<'s>(
    names: &Names<'_>,
    steps: &'s [BenchStep],
    limits: &TestLimits,
) -> Result<(Vec<Probe>, Vec<Step<'s>>), ErrorInfo> {
    let mut signals: Vec<Probe> = Vec::new();
    let mut plan = Vec::with_capacity(steps.len());
    let mut total = 0u64;
    for (i, step) in steps.iter().enumerate() {
        plan.push(match step {
            BenchStep::Set { target, on } => match find_switch(names, target) {
                Ok(id) => Step::Set(id, *on),
                Err(e) if is_timed(names, target) => {
                    return Err(at(i, e.with_hint("clocks run by themselves: use tick")));
                }
                Err(e) => return Err(at(i, e)),
            },
            BenchStep::Tick { count } => {
                total += u64::from(*count);
                if total > limits.ticks {
                    return Err(at(i, too_large(format!("more than {} ticks in one test", limits.ticks))));
                }
                Step::Tick(*count)
            }
            BenchStep::Expect { values } => {
                let mut wanted = Vec::with_capacity(values.len());
                for v in values {
                    let p = Probe::find(names, &v.key).map_err(|e| at(i, e))?;
                    if p.is_level() && !matches!(v.value.as_str(), "0" | "1" | "Z" | "X" | "z" | "x" | "-") {
                        let e = invalid(format!("{} cannot be `{}`", p.name, shown(&v.value)));
                        return Err(at(i, e.with_hint("a value is 0, 1, Z or X")));
                    }
                    let index = signals.iter().position(|s| s.name == p.name).unwrap_or_else(|| {
                        signals.push(p);
                        signals.len() - 1
                    });
                    if signals.len() > limits.outputs {
                        return Err(at(i, too_large(format!("at most {} signals can be tested", limits.outputs))));
                    }
                    wanted.push((index, v.value.as_str()));
                }
                Step::Expect(wanted)
            }
        });
    }
    Ok((signals, plan))
}

/// Runs the steps on a private copy that starts like a reset simulation:
/// flip-flops at 0, memories with their stored contents, clocks low,
/// switches as they are in the circuit. Stops at the first wrong value.
///
/// Cost: one compilation of the whole circuit, then what each step changes;
/// stopped at [`TestLimits::time`] and [`TestLimits::ticks`].
///
/// # Errors
/// Unknown names (with the step), limits, a bus conflict or race. Wrong
/// values are not an error: see [`BenchResult::passed`].
pub fn bench(circuit: &Circuit, steps: &[BenchStep], limits: &TestLimits) -> Result<Answer<BenchResult>, ErrorInfo> {
    let deadline = Deadline::new(limits);
    let names = Names::new(circuit);
    if steps.is_empty() {
        return Err(invalid("the test has no steps").with_hint("write set, tick and expect steps, one per line"));
    }
    if steps.len() > limits.steps {
        return Err(too_large(format!("{} steps; at most {} are possible", steps.len(), limits.steps)));
    }
    let (signals, plan) = prepare(&names, steps, limits)?;
    let mut sim = start(circuit).map_err(|e| {
        let e = explain_sim(&names, &e);
        ErrorInfo { message: format!("at the start: {}", e.message), ..e }
    })?;
    let values =
        |sim: &bw_sim::SimState| signals.iter().map(|p| p.value(&|id, k| sim.output(id, k))).collect::<Vec<_>>();
    let mut history = VecDeque::from([Moment { step: 0, action: "start".into(), tick: 0, values: values(&sim) }]);
    let (mut ticks, mut checked, mut wrong, mut failed_step) = (0u64, 0, Vec::new(), None);
    for (i, step) in plan.iter().enumerate() {
        let done = || format!("at step {} of {}", i + 1, plan.len());
        let action = match step {
            Step::Set(id, on) => {
                sim.set_switch(*id, *on).map_err(|e| at(i, explain_sim(&names, &e)))?;
                format!("set {} {}", names.of(*id), if *on { "on" } else { "off" })
            }
            Step::Tick(n) => {
                for k in 0..*n {
                    sim.tick().map_err(|e| at(i, explain_sim(&names, &e)))?;
                    ticks += 1;
                    if k % 16 == 0 {
                        deadline.check(done)?;
                    }
                }
                format!("tick {n}")
            }
            Step::Expect(wanted) => {
                let now = values(&sim);
                for &(s, expected) in wanted {
                    checked += 1;
                    if let (Some(p), Some(got)) = (signals.get(s), now.get(s))
                        && !p.matches(expected, got)
                    {
                        wrong.push(WrongValue { signal: p.name.clone(), expected: expected.into(), got: got.clone() });
                    }
                }
                if !wrong.is_empty() {
                    failed_step = Some(i + 1);
                    break;
                }
                continue;
            }
        };
        deadline.check(done)?;
        if history.len() == HISTORY {
            history.pop_front();
        }
        history.push_back(Moment { step: i + 1, action, tick: ticks, values: values(&sim) });
    }
    let data = BenchResult {
        passed: failed_step.is_none(),
        steps: failed_step.unwrap_or(plan.len()),
        ticks,
        checked,
        failed_step,
        wrong,
        signals: signals.iter().map(|p| p.name.clone()).collect(),
        history: history.into(),
    };
    Ok(Answer { text: bench_text(&data), data })
}

fn bench_text(r: &BenchResult) -> String {
    let mut text = String::new();
    let Some(step) = r.failed_step else {
        if r.checked == 0 {
            put!(text, "The {} ran, but there was no expect step, so nothing was checked.\n", count(r.steps, "step"));
        } else {
            put!(
                text,
                "Passed: {}, {}, {} as expected.\n",
                count(r.steps, "step"),
                count(usize::try_from(r.ticks).unwrap_or(usize::MAX), "tick"),
                count(r.checked, "value")
            );
        }
        return text;
    };
    put!(text, "Failed at step {step}:\n");
    for w in &r.wrong {
        put!(text, "{} is {}, expected {}\n", w.signal, w.got, w.expected);
    }
    put!(text, "Before that (step: action, tick, values):\n");
    for m in &r.history {
        let values: Vec<String> = r.signals.iter().zip(&m.values).map(|(s, v)| format!("{s}={v}")).collect();
        put!(text, "{}: {}, t={}, {}\n", m.step, m.action, m.tick, values.join(" "));
    }
    crate::kinds::finish(&mut text, "test fewer signals");
    text
}
