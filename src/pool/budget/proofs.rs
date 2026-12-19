use super::fits_daily_budget;
use crate::pool::state::{Data, Left, Policy, Start};

#[kani::proof]
fn daily_budget() {
    let remaining = kani::any();
    let in_flight = kani::any();
    let keep = kani::any();
    let count = kani::any();
    let fits = fits_daily_budget(remaining, in_flight, keep, count);
    let needed = u128::from(in_flight) + u128::from(keep) + u128::from(count);
    let balance = u128::from(remaining);
    assert_eq!(fits, needed <= balance);

    kani::cover!(fits && needed == balance && in_flight > 0 && keep > 0 && count > 1, "batch fits exactly");
    kani::cover!(!fits && needed == balance + 1 && count == 1, "one start short");
    kani::cover!(!fits && remaining == 0 && in_flight > 0 && count > 0, "already over budget");
    kani::cover!(
        !fits && remaining == u64::MAX && in_flight == 0 && keep == 1 && count == u64::MAX,
        "reserve overflow"
    );
}

fn start() -> Start {
    let policy = match kani::any::<u8>() {
        0 => Policy::Cargo,
        1 => Policy::Agent,
        _ => Policy::Mutants,
    };
    Start { token: String::new(), policy, count: kani::any(), holder: None, at: 0 }
}

#[kani::proof]
#[kani::unwind(3)]
fn starts_during_limits_read() {
    let read_ms = kani::any();
    let data = Data {
        starts: vec![start(), start()],
        left: vec![Left { at_ms: kani::any(), count: kani::any() }, Left { at_ms: kani::any(), count: kani::any() }],
        ..Data::default()
    };
    let live = u128::from(data.starts[0].count) + u128::from(data.starts[1].count);
    let pending = |l: &Left| if l.at_ms < read_ms { 0 } else { u128::from(l.count) };
    let [first, second] = [&data.left[0], &data.left[1]];
    let total = live + pending(first) + pending(second);
    let max = u128::from(u64::MAX);
    assert_eq!(u128::from(data.in_flight()), live.min(max));
    assert_eq!(u128::from(data.in_flight_since(read_ms)), total.min(max));

    kani::cover!(live > max, "active starts overflow");
    kani::cover!(live < max && total > max, "completed starts push the total over the limit");
    kani::cover!(
        first.at_ms == read_ms && second.at_ms < read_ms && first.count > 0 && second.count > 0 && total < max,
        "only the completion at the read boundary still counts"
    );
}
