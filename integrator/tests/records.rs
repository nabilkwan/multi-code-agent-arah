//! Run records written by the balancer itself, so that a change to its format is noticed here.

use integrator::pull;
use integrator::record::RunRecord;

fn load(name: &str) -> RunRecord {
    let text = std::fs::read_to_string(format!("tests/records/{name}.json")).unwrap();
    RunRecord::parse(&text).unwrap()
}

#[test]
fn an_approved_run_is_understood() {
    let record = load("approved");
    assert_eq!(
        record.approved_content().unwrap(),
        record.content.as_deref().unwrap()
    );
    let body = pull::body(&record, "run");
    assert!(
        body.contains(
            "| `Greet` | `ann` (ann, medium) | `rob` (rob, medium) | landed, normal risk |"
        ),
        "{body}"
    );
    assert!(
        body.contains("rejected 1 time, failed the checks 0 times"),
        "{body}"
    );
}

#[test]
fn a_judged_run_is_understood() {
    let record = load("judged");
    assert!(record.approved_content().is_ok());
    let body = pull::body(&record, "run");
    assert!(body.contains("`jo` (jo, high, judge)"), "{body}");
    assert!(
        body.contains("`rob` rejected it; `jo` sided with the author"),
        "{body}"
    );
}
