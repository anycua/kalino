use kalino_base::protocol::*;
use kalino_engine::{
    live::{input_event, thinking, Input},
    machine::{Core, CoreConfig},
};
use kalino_judge::safety::{refuse, same_step};
use kalino_planner::{
    brief::{own_tools, Machine},
    hosted::InferencePreferences,
};
use serde_json::{json, Value};

fn shell(command: &str) -> Step {
    Step {
        kind: "run_command".into(),
        args: json!({"command":command}).as_object().unwrap().clone(),
        ..Step::default()
    }
}

#[test]
fn closed_by_default() {
    for c in ["Get-ChildItem", "Get-Process"] {
        assert!(refuse(&shell(c), None, false, &[]).is_empty())
    }
    for c in [
        "Get-Process; Set-Content a b",
        "Get-ChildItem > file",
        "Get-Process\nRemove-Item a",
        "Invoke-WebRequest x",
        "Set-Date",
        "Get-Process $(x)",
    ] {
        assert!(!refuse(&shell(c), None, false, &[]).is_empty());
    }
    assert!(!same_step(&shell("echo a"), &shell("echo A")));
    for k in ["clipboard", "open_url", "cua_act"] {
        assert!(!refuse(
            &Step {
                kind: k.into(),
                ..Step::default()
            },
            None,
            false,
            &[]
        )
        .is_empty());
    }
    assert!(own_tools(&Machine::default(), false).is_empty());
    let m = Machine {
        local: true,
        cua: false,
        ..Machine::default()
    };
    assert_eq!(own_tools(&m, false).len(), 3);
    assert_eq!(own_tools(&Machine { cua: true, ..m }, false).len(), 6);
    let d=kalino_planner::chatgpt::chatgpt_decision(&[json!({"type":"function_call","call_id":"a","name":"run_command","arguments":"{\"command\":\"Get-Date\"}"})],1.,1.,800.,600.).unwrap();
    assert_eq!(check_decision(&d), "");
    assert_eq!(d.step.unwrap().kind, "run_command");
}
#[test]
fn input_and_overlay() {
    assert_eq!(
        input_event(&json!({"kind":"typed","text":" 你好 "})),
        Some(Input::Typed("你好".into()))
    );
    assert_eq!(
        input_event(&json!({"kind":"answer","id":"a","yes":false})),
        Some(Input::Answer("a".into(), false))
    );
    assert_eq!(input_event(&json!({"kind":"resume"})), Some(Input::Resume));
    for e in [
        json!({"kind":"answer","yes":true}),
        json!({"kind":"answer","id":"a","yes":"true"}),
        json!({"kind":"typed","text":" "}),
        json!({"kind":"set"}),
    ] {
        assert!(input_event(&e).is_none());
    }
    let show = thinking(
        &InferencePreferences {
            reasoning: "medium".into(),
            fast: true,
        },
        3,
    );
    assert_eq!(show.status, "Thinking");
    assert_eq!(
        show.meta.unwrap(),
        json!({"effort":"medium","fast":true,"step":3})
    );
}
#[test]
fn no_plan_for_noise() {
    let mut core = Core::new("test", CoreConfig::default(), None);
    for last in [false, true] {
        let out = core.handle(&Event::Speech(Speech {
            t: 1.0.into(),
            text: "嗯。".into(),
            r#final: last,
            lull: true,
        }));
        assert!(!out.iter().any(|e| matches!(
            e,
            Effect::Observe(_) | Effect::Plan(_) | Effect::Dispatch(_)
        )));
    }
}
fn asked() -> (Core, String) {
    let mut core = Core::new("test", CoreConfig::default(), None);
    let out = core.handle(&Event::Typed(Typed {
        t: 1.0.into(),
        text: "run".into(),
    }));
    let req = out
        .iter()
        .find_map(|e| {
            if let Effect::Observe(o) = e {
                Some(o.request.clone())
            } else {
                None
            }
        })
        .unwrap();
    let obs=serde_json::from_value(json!({"obs_id":"o","t":1,"clock":"","tz":"","frontmost":"app","focused":"win","windows":[],"elements":[],"screen":{"width":800,"height":600,"scale":1}})).unwrap();
    let out = core.handle(&Event::Observed(Observed {
        t: 2.0.into(),
        request: req,
        observation: Some(obs),
        error: String::new(),
    }));
    let req = out
        .iter()
        .find_map(|e| {
            if let Effect::Plan(p) = e {
                Some(p.request.clone())
            } else {
                None
            }
        })
        .unwrap();
    let d = Decision {
        kind: "act".into(),
        step: Some(shell("Write-Output hello")),
        ..Decision::default()
    };
    let out = core.handle(&Event::Planned(Planned {
        t: 3.0.into(),
        request: req,
        decision: Some(d),
        ..Planned::default()
    }));
    let ask = out
        .iter()
        .find_map(|e| {
            if let Effect::Show(s) = e {
                s.ask.as_ref()
            } else {
                None
            }
        })
        .unwrap();
    assert_eq!(ask["kind"], "shell");
    assert_eq!(ask["target"], "win");
    (core, ask["id"].as_str().unwrap().into())
}
#[test]
fn approval_is_one_shot() {
    for yes in [true, false] {
        let (mut core, id) = asked();
        assert!(core.inline_answer(4.0.into(), "stale", true).is_empty());
        let out = core.inline_answer(4.0.into(), &id, yes);
        assert!(out
            .iter()
            .any(|e| matches!(e,Effect::Show(s) if s.ask==Some(Value::Null))));
        assert_eq!(out.iter().any(|e|matches!(e,Effect::Dispatch(d) if d.action.window=="win" && !d.action.yes.is_empty() && d.action.args["command"]=="Write-Output hello")),yes);
        assert!(core.inline_answer(5.0.into(), &id, true).is_empty());
    }
}
