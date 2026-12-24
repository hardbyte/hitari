//! `load <url> <requests a second> <seconds>`. Requests start on time, however long others take, so
//! that a slow service shows in the times. Every tenth is of customer 42.

use std::time::{Duration, Instant};

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let arguments: Vec<String> = std::env::args().collect();
    let rate: f64 = arguments[2].parse().unwrap();
    let seconds: f64 = arguments[3].parse().unwrap();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let start = Instant::now();
    let mut requests = tokio::task::JoinSet::new();
    let mut times = Vec::new();
    for number in 0..(rate * seconds) as u64 {
        let due = start + Duration::from_secs_f64(number as f64 / rate);
        tokio::time::sleep_until(due.into()).await;
        let customer = if number % 10 == 0 { "42" } else { "1" };
        let request = client.get(&arguments[1]).header("x-customer-id", customer);
        requests.spawn(async move {
            let is_ok = async { request.send().await?.bytes().await }.await.is_ok();
            (is_ok, due.elapsed())
        });
        while let Some(done) = requests.try_join_next() {
            times.push(done.unwrap());
        }
    }
    times.extend(requests.join_all().await);
    let failed = times.iter().filter(|(is_ok, _)| !is_ok).count();
    let mut times: Vec<_> = times
        .into_iter()
        .map(|(_, time)| time.as_secs_f64() * 1e3)
        .collect();
    times.sort_by(f64::total_cmp);
    let at = |share: f64| times[((times.len() - 1) as f64 * share) as usize];
    println!(
        r#"{{"requests": {}, "failed": {failed}, "p50": {:.3}, "p99": {:.3}}}"#,
        times.len(),
        at(0.5),
        at(0.99)
    );
}
