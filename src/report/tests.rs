// Released under the MIT License.
// Copyright, 2026, by Samuel Williams.

use super::*;
use crate::statistics::{Request, Timing};
use base_benchmark::{Direction, Measurement};

const MS: u64 = 1_000_000;

fn timing(closed: bool) -> Timing {
    Timing {
        closed,
        start: 0,
        window_start: 10 * MS,
        window_end: 20 * MS,
        interval: 5 * MS,
    }
}

/// A report of `mode` with two workers whose statistics `fill` sets.
fn report(
    mode: Mode,
    fill: impl Fn(usize, &mut WorkerStatistics, &mut ConnectionCounters),
) -> Report {
    let timing = timing(mode == Mode::Closed);
    let workers: Vec<WorkerReport> = (0..2)
        .map(|index| {
            let mut statistics = WorkerStatistics::new(&timing);
            let mut connection = ConnectionCounters::default();
            fill(index, &mut statistics, &mut connection);
            WorkerReport {
                cpu: Some(index + 2),
                affinity: vec![index + 2],
                statistics,
                connections: vec![connection, ConnectionCounters::default()],
                // The second worker's CPU time in software interrupts could not be read.
                softirq: (index == 0).then_some(3 * MS),
            }
        })
        .collect();
    Report {
        mode,
        parameters: json!({"rate": 1000, "connections": 4, "depth": 1, "workers": 2, "warmup_ns": 10 * MS}),
        signature: "http1 status 200 body any".to_owned(),
        sample: Sample::new(1),
        total: merge(&workers),
        workers,
        planned: 10,
        window: 10 * MS,
        window_end: 20 * MS,
        interval: 5 * MS,
        busy_limit: 0.9,
        schedule_lag_limit: 50_000,
        shortfall_limit: 0.1,
        starved_limit: 0.25,
        connection_details: false,
        preflight_requests: 1,
        markers: None,
        context: json!({"version": "test"}),
    }
}

fn complete(
    timing: &Timing,
    statistics: &mut WorkerStatistics,
    connection: &mut ConnectionCounters,
    planned: u64,
    now: u64,
) {
    let request = Request {
        ordinal: 0,
        planned,
        sent: planned + 100,
        eligible: planned + 50,
    };
    statistics.complete(timing, &request, now, None, connection);
}

fn value(record: &ProcessRecord, name: &str) -> Measurement {
    record.samples[0]
        .metric(name)
        .unwrap_or_else(|| panic!("{name}"))
        .measurement
        .clone()
}

#[test]
fn digests_are_fnv_1a() {
    assert_eq!(digest(b""), "cbf29ce484222325");
    assert_eq!(digest(b"a"), "af63dc4c8601ec8c");
}

#[test]
fn spreads() {
    assert_eq!(Spread::of(&[]), None);
    let even = Spread::of(&[4.0, 1.0, 3.0, 0.0]).unwrap();
    assert_eq!(
        (
            even.minimum,
            even.median,
            even.maximum,
            even.mean,
            even.zero
        ),
        (0.0, 2.0, 4.0, 2.0, 1)
    );
    assert!((even.jain - 64.0 / (4.0 * 26.0)).abs() < 1e-12);
    assert!((even.coefficient_of_variation - 2.5f64.sqrt() / 2.0).abs() < 1e-12);
    let odd = Spread::of(&[5.0, 5.0, 5.0]).unwrap();
    assert_eq!(
        (odd.median, odd.jain, odd.coefficient_of_variation),
        (5.0, 1.0, 0.0)
    );
    let zero = Spread::of(&[0.0, 0.0]).unwrap();
    assert_eq!(
        (zero.jain, zero.coefficient_of_variation, zero.zero),
        (1.0, 0.0, 2)
    );
    assert_eq!(zero.to_json()["jain"], 1.0);
}

#[test]
fn durations_read_well() {
    assert_eq!(micros(1500), "1.50 µs");
    assert_eq!(micros(2_500_000), "2.500 ms");
    assert_eq!(micros(3_000_000_000), "3.000 s");
}

#[test]
fn open_loop_records() {
    let timing = timing(false);
    let mut report = report(Mode::Rate, |index, statistics, connection| {
        for planned in [11, 12, 13, 14, 15] {
            statistics.reached(&timing, planned * MS, planned * MS + 20);
            complete(
                &timing,
                statistics,
                connection,
                planned * MS,
                planned * MS + 1000 * (index as u64 + 1),
            );
        }
        // Reaching requests planned outside the window is not measured.
        statistics.reached(&timing, 9 * MS, 10 * MS);
        statistics.reached(&timing, 20 * MS, 30 * MS);
        // Every request planned in the window was reached in it, but one was sent after it, within the limit of one in ten.
        statistics.reached_in_window = 5;
        statistics.sent_in_window = 5 - index as u64;
        statistics.busy = 2 * MS;
        statistics.last_outcome = Some(21 * MS);
    });
    // The controller's interval, as a run measures it.
    report.sample = base_benchmark::Interval::start()
        .unwrap()
        .finish(1)
        .unwrap();
    assert_eq!(report.operations(), 10);
    assert_eq!(report.busy_fractions(), [0.2, 0.2]);
    assert_eq!(report.shortfall(), 1);
    assert_eq!(
        (report.schedule_shortfall(), report.connection_shortfall()),
        (0, 1)
    );
    assert!(report.saturation().is_empty());
    assert_eq!(report.held_back(), None);
    let record = report.record().unwrap();
    record.validate().unwrap();
    assert_eq!(record.samples[0].operations, 10);
    assert_eq!(
        value(&record, "sent_in_window_shortfall"),
        Measurement::Total { value: 1 }
    );
    assert_eq!(
        value(&record, "schedule_shortfall"),
        Measurement::Total { value: 0 }
    );
    assert_eq!(
        value(&record, "connection_shortfall"),
        Measurement::Total { value: 1 }
    );
    assert_eq!(
        value(&record, "schedule_lag_maximum"),
        Measurement::Quantile {
            quantile: 1.0,
            value: 20.0
        }
    );
    assert_eq!(
        value(&record, "responses_valid"),
        Measurement::Total { value: 10 }
    );
    assert_eq!(
        value(&record, "requests_planned"),
        Measurement::Total { value: 10 }
    );
    // Only properties of the server rank subjects; the client's diagnostics are neutral.
    let direction = |name: &str| record.samples[0].metric(name).unwrap().direction;
    for name in [
        "responses_valid",
        "requests_planned",
        "completed_in_window",
        "sent_in_window",
        "client_saturated",
        "worker_busy_time_maximum",
        "connection_completions_minimum",
        "drain_time",
        "dispatch_lag_p99",
        "dispatch_lag_mean",
        "schedule_lag_p99",
        "schedule_lag_mean",
        "sent_in_window_shortfall",
        "schedule_shortfall",
        "connection_shortfall",
        "cpu_time",
        "user_cpu_time",
        "system_cpu_time",
        "voluntary_context_switches",
        "involuntary_context_switches",
    ] {
        assert_eq!(direction(name), Direction::Neutral, "{name}");
    }
    for name in [
        "wall_time",
        "responses_invalid",
        "errors",
        "errors_timeout",
        "connect_errors",
        "latency_p99",
        "latency_mean",
        "round_trip_p99",
        "send_delay_maximum",
        "connections_starved",
        "connections_starved_fraction",
        "starved_span_maximum",
        "response_wait_maximum",
    ] {
        assert_eq!(direction(name), Direction::LowerIsBetter, "{name}");
    }
    // The longest starved span and wait run on into the drain, so they are attached to the window rather than of it; every other metric of the run's own is of the window, but the controller's interval and the failed connection attempts of the whole run.
    let phase = |name: &str| record.samples[0].metric(name).unwrap().phase;
    for name in [
        "starved_span_maximum",
        "response_wait_maximum",
        "drain_time",
    ] {
        assert_eq!(phase(name), Phase::Attached, "{name}");
    }
    for name in ["connections_starved", "connections_starved_fraction"] {
        assert_eq!(phase(name), Phase::Measured, "{name}");
    }
    // No connection had requests planned in the window go unanswered, and none had a starved span.
    assert_eq!(
        value(&record, "connections_starved"),
        Measurement::Mean { value: 0.0 }
    );
    assert_eq!(
        value(&record, "starved_span_maximum"),
        Measurement::Quantile {
            quantile: 1.0,
            value: 0.0
        }
    );
    assert_eq!(
        value(&record, "response_wait_maximum"),
        Measurement::Quantile {
            quantile: 1.0,
            value: 2000.0
        }
    );
    assert_eq!(
        value(&record, "latency_maximum"),
        Measurement::Quantile {
            quantile: 1.0,
            value: 2000.0
        }
    );
    assert_eq!(
        value(&record, "latency_mean"),
        Measurement::Mean { value: 1500.0 }
    );
    assert_eq!(
        value(&record, "dispatch_lag_p50"),
        Measurement::Quantile {
            quantile: 0.5,
            value: 50.0
        }
    );
    assert_eq!(
        value(&record, "drain_time"),
        Measurement::Mean { value: MS as f64 }
    );
    assert_eq!(
        value(&record, "client_saturated"),
        Measurement::Mean { value: 0.0 }
    );
    assert_eq!(
        value(&record, "worker_busy_time_maximum"),
        Measurement::Mean {
            value: 2.0 * MS as f64
        }
    );
    assert_eq!(
        value(&record, "connection_completions_minimum"),
        Measurement::Mean { value: 0.0 }
    );
    assert_eq!(
        value(&record, "connection_completions_maximum"),
        Measurement::Mean { value: 5.0 }
    );
    assert!(record.samples[0].metric("service_time_p50").is_none());
    let extension = &record.extensions[EXTENSION];
    assert_eq!(extension["planned"], 10);
    assert_eq!(extension["workers"][1]["cpu"], 3);
    assert_eq!(extension["workers"][1]["affinity"], json!([3]));
    assert_eq!(extension["workers"][0]["softirq_ns"], 3 * MS);
    assert_eq!(extension["workers"][1]["softirq_ns"], Value::Null);
    assert_eq!(extension["workers"][1]["schedule_lag_p99_ns"], 20);
    assert_eq!(extension["histograms"]["schedule_lag"]["count"], 10);
    assert_eq!(
        extension["saturation"],
        json!({
            "saturated": false,
            "reasons": [],
            "busy_limit": 0.9,
            "schedule_lag_limit_ns": 50_000,
            "shortfall_limit": 0.1,
        })
    );
    assert_eq!(
        extension["shortfall"],
        json!({"sent": 1, "schedule": 0, "connection": 1, "held_back": null})
    );
    assert_eq!(
        extension["starvation"],
        json!({
            "connections": 4,
            "starved": 0,
            "fraction": 0.0,
            "unanswered": 0,
            "long_span": 0,
            "drain_only": 0,
            "limit": 0.25,
            "span_limit_ns": 2_500_000,
            "span_maximum_ns": 0,
            "wait_maximum_ns": 2000,
            "wait_maximum_unanswered": false,
            "reason": null,
        })
    );
    assert_eq!(extension["preflight_requests"], 1);
    assert_eq!(extension["intervals"][0]["latency_count"], 8);
    assert_eq!(extension["intervals"][1]["offset_ns"], 5 * MS);
    assert_eq!(extension["fairness"]["connection_completions"]["zero"], 2);
    assert_eq!(
        extension["fairness"]["connection_mean_latency_ns"]["minimum"],
        1000.0
    );
    assert!(extension.get("connection_details").is_none());
    let summary = report.summary();
    assert!(summary.starts_with("base-benchmark-load rate: 1000/s offered over 4 connections, depth 1, 2 workers; 10.000 ms warmup, 10.000 ms measured"), "{summary}");
    assert!(summary.contains("measured cohort: 10 planned; 10 valid"));
    assert!(summary.contains("latency: p50 1.00 µs"));
    assert!(summary.contains("schedule_lag: p50 0.02 µs"), "{summary}");
    assert!(summary.contains("drained in 1.000 ms"));
    assert!(summary.contains("workers busy: 20% 20%; not saturated"));
    assert!(!summary.contains("problems"));
    assert!(
        summary.contains(
            "\nstarved: none of 4 connections; the longest the server left a connection without a response was 0.00 µs, and the longest wait for a response was 2.00 µs\n"
        ),
        "{summary}"
    );
    // The open loop's cohort is drained by plan, so it has no drain period to state.
    assert!(!summary.contains("then drained"));
}

#[test]
fn closed_loop_records_and_details() {
    let timing = timing(true);
    let mut report = report(Mode::Closed, |index, statistics, connection| {
        if index == 0 {
            // Answered at 12 ms, then left without a response until the run's end, 3 ms of it in the window.
            connection.span_maximum = 5 * MS;
            connection.span_window_maximum = 3 * MS;
            complete(&timing, statistics, connection, 0, 12 * MS);
            statistics.fail(
                &timing,
                &Request {
                    ordinal: 0,
                    planned: 0,
                    sent: 13 * MS,
                    eligible: 0,
                },
                14 * MS,
                ErrorKind::Reset,
                connection,
            );
        }
    });
    report.connection_details = true;
    assert_eq!(report.operations(), 1);
    let record = report.record().unwrap();
    assert!(record.samples[0].metric("latency_p50").is_none());
    assert!(record.samples[0].metric("requests_planned").is_none());
    let direction = |name: &str| record.samples[0].metric(name).unwrap().direction;
    assert_eq!(direction("service_time_p99"), Direction::LowerIsBetter);
    assert_eq!(direction("dispatch_lag_p99"), Direction::Neutral);
    // The closed loop has no schedule, so no schedule lag, shortfall, or limits on them.
    assert!(record.samples[0].metric("schedule_lag_p99").is_none());
    assert!(
        record.samples[0]
            .metric("sent_in_window_shortfall")
            .is_none()
    );
    assert_eq!(report.shortfall(), 0);
    assert_eq!(
        (report.schedule_shortfall(), report.connection_shortfall()),
        (0, 0)
    );
    for name in ["schedule_shortfall", "connection_shortfall"] {
        assert!(record.samples[0].metric(name).is_none(), "{name}");
    }
    let saturation = &record.extensions[EXTENSION]["saturation"];
    assert_eq!(saturation["schedule_lag_limit_ns"], Value::Null);
    assert_eq!(record.extensions[EXTENSION]["shortfall"], Value::Null);
    assert_eq!(
        value(&record, "service_time_maximum"),
        Measurement::Quantile {
            quantile: 1.0,
            value: (12 * MS - 100) as f64
        }
    );
    assert_eq!(
        value(&record, "errors_reset"),
        Measurement::Total { value: 1 }
    );
    assert_eq!(
        value(&record, "drain_time"),
        Measurement::Mean { value: 0.0 }
    );
    let extension = &record.extensions[EXTENSION];
    assert_eq!(extension["planned"], Value::Null);
    let details = extension["connection_details"].as_array().unwrap();
    assert_eq!(details.len(), 4);
    assert_eq!(details[0]["valid"], 1);
    assert_eq!(details[0]["errors"], 1);
    assert_eq!(details[1]["mean_latency_ns"], Value::Null);
    assert_eq!(details[2]["worker"], 1);
    // In the closed loop, every connection is expected to be answered in the window, and three were not; the first was, but then had a starved span longer than a quarter of the window, in the window too. Each request waits from its send.
    assert_eq!(details[0]["planned"], Value::Null);
    assert_eq!(
        (
            &details[0]["starved"],
            &details[0]["drain_only"],
            &details[0]["wait_maximum_ns"]
        ),
        (&json!(true), &json!(false), &json!(12 * MS - 100))
    );
    assert_eq!(
        (
            &details[0]["span_maximum_ns"],
            &details[0]["span_window_maximum_ns"]
        ),
        (&json!(5 * MS), &json!(3 * MS))
    );
    assert_eq!(details[1]["starved"], true);
    assert_eq!(
        report.starvation(),
        Starvation {
            connections: 4,
            starved: 4,
            unanswered: 3,
            long_span: 1,
            drain_only: 0,
            span_maximum: 5 * MS,
            wait_maximum: 12 * MS - 100,
            wait_unanswered: false,
        }
    );
    let starvation = &extension["starvation"];
    assert_eq!(
        (
            &starvation["unanswered"],
            &starvation["long_span"],
            &starvation["drain_only"]
        ),
        (&json!(3), &json!(1), &json!(0))
    );
    let summary = report.summary();
    assert!(summary.contains("closed loop over 4 connections"));
    assert!(summary.contains("measured window: 1 valid, 0 invalid, 1 failed"));
    assert!(
        summary.contains(
            "in flight at the window's end, then drained: 0 valid, 0 invalid, 0 failed\n"
        )
    );
    assert!(summary.contains("problems: 1 reset"));
    assert!(
        summary.contains("\nSTARVED: 4 of 4 connections (100.00%) were starved: the server answered none of the requests of 3 of them in the window; the server left 1 of them without a response, with a request outstanding or due, for longer than 2.500 ms (25% of the 10.000 ms window); the limit is shorter than the median round trip, 12.000 ms, so even a fair server would exceed it: lengthen the window or raise `--starved-limit`; the longest the server left a connection without a response was 5.000 ms, and the longest wait for a response was 12.000 ms\n"),
        "{summary}"
    );
}

#[test]
fn records_need_operations() {
    let report = report(Mode::Closed, |_, _, _| {});
    let error = report.record().unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert_eq!(
        error.to_string(),
        "no valid response completed in the measured window"
    );
    // Operations are successes only, so a planned cohort without a valid response has none either, whatever its outcomes.
    let timing = timing(false);
    let report = self::report(Mode::Rate, |_, statistics, connection| {
        let request = Request {
            ordinal: 0,
            planned: 11 * MS,
            sent: 11 * MS,
            eligible: 11 * MS,
        };
        statistics.complete(
            &timing,
            &request,
            12 * MS,
            Some(InvalidKind::Body),
            connection,
        );
        statistics.fail(&timing, &request, 12 * MS, ErrorKind::Reset, connection);
    });
    assert_eq!(report.operations(), 0);
    let error = report.record().unwrap_err();
    assert_eq!(
        error.to_string(),
        "no valid response to a request planned in the measured window"
    );
    // The summary is still written, with empty distributions.
    let summary = report.summary();
    assert!(
        summary.contains("10 planned; 0 valid, 2 invalid, 2 failed"),
        "{summary}"
    );
    assert!(summary.contains("latency: p50 -"), "{summary}");
}

#[test]
fn saturation_and_failures() {
    let timing = timing(false);
    let mut report = report(Mode::Rate, |index, statistics, connection| {
        statistics.busy = if index == 0 { 95 * MS / 10 } else { MS };
        // Worker 0 reached its request 60 µs late, worker 1 on time.
        statistics.reached(&timing, 11 * MS, 11 * MS + 60_000 * (1 - index as u64));
        // Each worker reached and sent four of its five requests planned in the window.
        statistics.reached_in_window = 4;
        statistics.sent_in_window = 4;
        complete(&timing, statistics, connection, 11 * MS, 12 * MS);
        statistics.complete(
            &timing,
            &Request {
                ordinal: 0,
                planned: 11 * MS,
                sent: 11 * MS,
                eligible: 11 * MS,
            },
            12 * MS,
            Some(InvalidKind::Status),
            connection,
        );
        statistics.fail(
            &timing,
            &Request {
                ordinal: 0,
                planned: 5 * MS,
                sent: 5 * MS,
                eligible: 5 * MS,
            },
            6 * MS,
            ErrorKind::Timeout,
            connection,
        );
        statistics.connect_errors = 1;
    });
    let saturation = report.saturation();
    assert_eq!(
        saturation,
        [
            "worker 0 was busy for 95.0% of the window",
            "worker 0's 99th percentile schedule lag, 60.00 µs, exceeds 50.00 µs",
            "the workers reached 2 fewer requests in the window than the 10 planned in it (20.00%)",
        ]
    );
    assert_eq!(report.held_back(), None);
    let none = FailOn::default();
    assert!(report.failures(none).is_empty());
    let all = FailOn {
        invalid: true,
        errors: true,
        saturated: true,
        starved: true,
    };
    let failures = report.failures(all);
    assert_eq!(failures[0], "2 invalid responses");
    assert_eq!(
        failures[1],
        "2 failed requests and 2 failed connection attempts"
    );
    assert_eq!(failures.len(), 5);
    assert!(failures[2].starts_with("the client was saturated: worker 0"));
    assert!(failures[4].starts_with("the client was saturated: the workers reached 2 fewer"));
    let record = report.record().unwrap();
    assert_eq!(
        value(&record, "client_saturated"),
        Measurement::Mean { value: 1.0 }
    );
    assert_eq!(
        record.extensions[EXTENSION]["saturation"]["saturated"],
        true
    );
    assert!(report.summary().contains("SATURATED: worker 0"));
    assert!(report.summary().contains("problems: 2 invalid (status)"));
    assert_eq!(record.extensions[EXTENSION]["shortfall"]["schedule"], 2);
    // At the limits, the lag and the shortfall are not reasons.
    report.schedule_lag_limit = 60_000;
    report.shortfall_limit = 0.2;
    assert_eq!(report.saturation().len(), 1);
}

/// Every worker's schedule lag is judged, not only the first's.
#[test]
fn a_late_worker_saturates_the_client_whichever_it_is() {
    let timing = timing(false);
    let report = report(Mode::Rate, |index, statistics, _| {
        statistics.reached(&timing, 11 * MS, 11 * MS + 60_000 * index as u64);
        // Each worker reached and sent its five requests planned in the window.
        statistics.reached_in_window = 5;
        statistics.sent_in_window = 5;
    });
    assert_eq!(
        report.saturation(),
        ["worker 1's 99th percentile schedule lag, 60.00 µs, exceeds 50.00 µs"]
    );
}

/// Requests the workers reached in the window, but whose connections were still awaiting the server's responses at its end, were held back by the server: the window did not carry the offered rate, but the client kept its schedule, so it is not saturated, and `--fail-on saturated` keeps the record.
#[test]
fn a_shortfall_the_server_held_back_does_not_saturate_the_client() {
    let timing = timing(false);
    let mut report = report(Mode::Rate, |_, statistics, connection| {
        statistics.reached(&timing, 11 * MS, 11 * MS);
        statistics.busy = MS;
        statistics.reached_in_window = 5;
        // Each worker sent three of the five requests it reached.
        statistics.sent_in_window = 3;
        complete(&timing, statistics, connection, 11 * MS, 12 * MS);
    });
    assert_eq!(
        (
            report.shortfall(),
            report.schedule_shortfall(),
            report.connection_shortfall()
        ),
        (4, 0, 4)
    );
    assert!(report.saturation().is_empty());
    let held_back = "the server held back 4 requests (40.00% of the 10 planned in the window): the workers reached them in the window, but sent them after it, since their connections were awaiting responses or reconnecting; with 4 × 1 outstanding requests, the connections carry the offered 1000/s only while the round trip stays under 4.000 ms, so if the server's healthy round trip is longer, the run needs more connections or depth";
    assert_eq!(report.held_back().as_deref(), Some(held_back));
    let all = FailOn {
        invalid: true,
        errors: true,
        saturated: true,
        starved: true,
    };
    assert!(report.failures(all).is_empty());
    let record = report.record().unwrap();
    assert_eq!(
        value(&record, "client_saturated"),
        Measurement::Mean { value: 0.0 }
    );
    assert_eq!(
        value(&record, "connection_shortfall"),
        Measurement::Total { value: 4 }
    );
    let extension = &record.extensions[EXTENSION];
    assert_eq!(extension["saturation"]["saturated"], false);
    assert_eq!(extension["shortfall"]["held_back"], held_back);
    let summary = report.summary();
    assert!(summary.contains("; not saturated\n"), "{summary}");
    assert!(
        summary.contains(&format!("shortfall: {held_back}\n")),
        "{summary}"
    );
    // When the client is saturated too, it may have read the responses that make room late, so the server is not named.
    report.busy_limit = 0.05;
    assert_eq!(
        report.held_back().as_deref(),
        Some(
            "the connections (4 × 1 outstanding) held back 4 requests (40.00% of the 10 planned in the window): the workers reached them in the window, but sent them after it, since their connections were awaiting responses or reconnecting; the server is not named, since the client was saturated, so the workers may have read late the responses that make room, and with 4 × 1 outstanding requests, the connections carry the offered 1000/s only while the round trip stays under 4.000 ms"
        )
    );
    // At the limit, it is not held back.
    report.shortfall_limit = 0.4;
    assert_eq!(report.held_back(), None);
    assert!(!report.summary().contains("shortfall:"));
}

/// A worker that stalls briefly just before the window's end leaves requests on full connections without its busy time or 99th percentile schedule lag showing it, so a worker that reached any request later than the schedule lag limit keeps the server from being named for the requests held back.
#[test]
fn a_late_worker_keeps_the_server_from_being_named() {
    let timing = timing(false);
    let mut report = report(Mode::Rate, |index, statistics, _| {
        // Two hundred requests reached on time keep the 99th percentile within the limit; the last, reached 2 ms late, does not.
        for planned in 0..200 {
            statistics.reached(&timing, 11 * MS + planned, 11 * MS + planned + 20);
        }
        if index == 1 {
            statistics.reached(&timing, 18 * MS, 20 * MS);
        }
        statistics.reached_in_window = 5;
        statistics.sent_in_window = 3;
    });
    assert!(report.saturation().is_empty());
    assert_eq!(
        report.held_back().as_deref(),
        Some(
            "the connections (4 × 1 outstanding) held back 4 requests (40.00% of the 10 planned in the window): the workers reached them in the window, but sent them after it, since their connections were awaiting responses or reconnecting; the server is not named, since a worker reached a request 2.000 ms late, more than 50.00 µs, so the workers may have read late the responses that make room, and with 4 × 1 outstanding requests, the connections carry the offered 1000/s only while the round trip stays under 4.000 ms"
        )
    );
    // At the limit, the worker kept its schedule, and the server is named, with the connections' capacity, since too few connections for a healthy round trip are full whatever the server does.
    report.schedule_lag_limit = 2 * MS;
    report.parameters["connections"] = 1.into();
    report.parameters["rate"] = 100_000.into();
    assert_eq!(
        report.held_back().as_deref(),
        Some(
            "the server held back 4 requests (40.00% of the 10 planned in the window): the workers reached them in the window, but sent them after it, since their connections were awaiting responses or reconnecting; with 1 × 1 outstanding request, the connections carry the offered 100000/s only while the round trip stays under 10.00 µs, so if the server's healthy round trip is longer, the run needs more connections or depth"
        )
    );
}

/// Workers that start the window behind their schedule reach more requests in it than were planned in it. Here each reached seven and sent five of its five planned: the window carried its rate, so nothing was held back, and the parts, like the shortfall, are zero.
#[test]
fn a_backlog_from_before_the_window_is_not_held_back() {
    let report = report(Mode::Rate, |_, statistics, _| {
        statistics.reached_in_window = 7;
        statistics.sent_in_window = 5;
    });
    assert_eq!(
        (
            report.shortfall(),
            report.schedule_shortfall(),
            report.connection_shortfall()
        ),
        (0, 0, 0)
    );
    assert_eq!(report.held_back(), None);
    // Sending one fewer of them leaves a shortfall of two, all the connections' part, though the workers reached four more than they sent.
    let report = self::report(Mode::Rate, |_, statistics, _| {
        statistics.reached_in_window = 7;
        statistics.sent_in_window = 4;
    });
    assert_eq!(
        (
            report.shortfall(),
            report.schedule_shortfall(),
            report.connection_shortfall()
        ),
        (2, 0, 2)
    );
}

/// Workers that send, in the window, a backlog they reached before it send more requests in it than they reach. Here each reached three and sent four of its five planned: the shortfall of two is all the client's part, though the workers reached four fewer than were planned.
#[test]
fn a_backlog_sent_in_the_window_leaves_the_schedule_its_part() {
    let report = report(Mode::Rate, |_, statistics, _| {
        statistics.reached_in_window = 3;
        statistics.sent_in_window = 4;
    });
    assert_eq!(
        (
            report.shortfall(),
            report.schedule_shortfall(),
            report.connection_shortfall()
        ),
        (2, 2, 0)
    );
    assert_eq!(
        report.saturation(),
        ["the workers reached 2 fewer requests in the window than the 10 planned in it (20.00%)"]
    );
    assert_eq!(report.held_back(), None);
}

/// One request is a request.
#[test]
fn one_request_is_singular() {
    let mut report = report(Mode::Rate, |index, statistics, _| {
        statistics.reached_in_window = 5 - index as u64;
        statistics.sent_in_window = 4 - index as u64;
    });
    report.shortfall_limit = 0.01;
    // The workers reached nine and sent seven of the ten planned.
    assert_eq!(
        report.saturation(),
        ["the workers reached 1 fewer request in the window than the 10 planned in it (10.00%)"]
    );
    report.planned = 9;
    assert!(report.saturation().is_empty());
    assert!(
        report
            .held_back()
            .unwrap()
            .starts_with("the server held back 2 requests (22.22% of the 9 planned"),
    );
    report.planned = 8;
    assert!(
        report
            .held_back()
            .unwrap()
            .starts_with("the server held back 1 request (12.50% of the 8 planned"),
    );
}

/// A connection is starved when the server answered none of its requests of the measured period, or left it without a response for longer than a quarter of the window. In the open loop, only a connection with requests planned in the window can go unanswered. Starvation is the server's doing, so it never saturates the client, and the requests a starved connection holds back are the server's.
#[test]
fn starved_connections_are_the_servers_doing() {
    let timing = timing(false);
    let mut report = report(Mode::Rate, |index, statistics, connection| {
        connection.planned = 5;
        statistics.reached(&timing, 11 * MS, 11 * MS);
        statistics.busy = MS;
        statistics.reached_in_window = 5;
        statistics.sent_in_window = 3;
        if index == 0 {
            complete(&timing, statistics, connection, 11 * MS, 12 * MS);
        } else {
            // Never answered: its request timed out after 5 ms, and the others were never sent.
            statistics.fail(
                &timing,
                &Request {
                    ordinal: 1,
                    planned: 11 * MS,
                    sent: 11 * MS,
                    eligible: 11 * MS,
                },
                16 * MS,
                ErrorKind::Timeout,
                connection,
            );
        }
    });
    report.connection_details = true;
    assert_eq!(
        report.starvation(),
        Starvation {
            connections: 4,
            starved: 1,
            unanswered: 1,
            long_span: 0,
            drain_only: 0,
            span_maximum: 0,
            wait_maximum: 5 * MS,
            wait_unanswered: true,
        }
    );
    let reason = "1 of 4 connections (25.00%) was starved: the server answered none of the requests of 1 of them in the window; the longest the server left a connection without a response was 0.00 µs, and the longest wait for a response was at least 5.000 ms, and its request was never answered";
    assert_eq!(report.starved().as_deref(), Some(reason));
    assert!(report.saturation().is_empty());
    assert!(report.failures(FailOn::default()).is_empty());
    let starved = FailOn {
        starved: true,
        ..FailOn::default()
    };
    assert_eq!(report.failures(starved), [reason]);
    assert!(
        report.held_back().unwrap().ends_with(
            "; 1 of the 4 connections was starved, with requests the server left waiting"
        )
    );
    let summary = report.summary();
    assert!(
        summary.contains(&format!("\nSTARVED: {reason}\n")),
        "{summary}"
    );
    let record = report.record().unwrap();
    record.validate().unwrap();
    assert_eq!(
        value(&record, "connections_starved"),
        Measurement::Mean { value: 1.0 }
    );
    assert_eq!(
        value(&record, "connections_starved_fraction"),
        Measurement::Mean { value: 0.25 }
    );
    assert_eq!(
        value(&record, "response_wait_maximum"),
        Measurement::Quantile {
            quantile: 1.0,
            value: (5 * MS) as f64
        }
    );
    let extension = &record.extensions[EXTENSION];
    assert_eq!(extension["starvation"]["reason"], reason);
    let details = extension["connection_details"].as_array().unwrap();
    assert_eq!(
        (&details[2]["starved"], &details[2]["planned"]),
        (&json!(true), &json!(5))
    );
    assert_eq!(details[2]["wait_maximum_unanswered"], true);
    // A connection with nothing planned in the window cannot go unanswered in it.
    assert_eq!(details[3]["starved"], false);
    // An invalid response is an answer, though not a success.
    report.workers[1].connections[0].invalid = 1;
    assert_eq!(report.starvation().starved, 0);
    assert_eq!(report.starved(), None);
    // A starved span longer than a quarter of the window starves a connection, however it ended; one as long as that does not.
    let limit = report.span_limit();
    assert_eq!(limit, 2_500_000);
    let counters = &mut report.workers[1].connections[0];
    (counters.span_maximum, counters.span_window_maximum) = (limit + 1, limit + 1);
    assert_eq!(
        report.starved().as_deref(),
        Some(
            "1 of 4 connections (25.00%) was starved: the server left 1 of them without a response, with a request outstanding or due, for longer than 2.500 ms (25% of the 10.000 ms window); the longest the server left a connection without a response was 2.500 ms, and the longest wait for a response was at least 5.000 ms, and its request was never answered"
        )
    );
    let counters = &mut report.workers[1].connections[0];
    (counters.span_maximum, counters.span_window_maximum) = (limit, limit);
    assert_eq!(report.starved(), None);
    assert!(
        report
            .summary()
            .contains("\nstarved: none of 4 connections; the longest the server left a connection without a response was 2.500 ms, and the longest wait for a response was at least 5.000 ms, and its request was never answered\n")
    );
    // A span longer than the limit only with the drain is reported, but in the window it was within the limit, if only just, so it does not fail the run.
    let counters = &mut report.workers[0].connections[0];
    (counters.span_maximum, counters.span_window_maximum) = (4 * MS, limit);
    let starvation = report.starvation();
    assert_eq!(
        (
            starvation.starved,
            starvation.drain_only,
            starvation.in_window()
        ),
        (1, 1, 0)
    );
    let reason = "1 of 4 connections (25.00%) was starved: the server left 1 of them without a response, with a request outstanding or due, for longer than 2.500 ms (25% of the 10.000 ms window); 1 of them only in the drain, after the window: in the window, the server answered them, and their starved spans were within the limit; the longest the server left a connection without a response was 4.000 ms, and the longest wait for a response was at least 5.000 ms, and its request was never answered";
    assert_eq!(report.starved().as_deref(), Some(reason));
    assert!(report.failures(starved).is_empty());
    assert!(
        report.summary().contains(&format!("\nSTARVED: {reason}\n")),
        "{}",
        report.summary()
    );
    // A connection without a response to any of its requests planned in the window is never starved only in the drain, however short its spans in the window.
    report.workers[0].connections[0].valid = 0;
    assert_eq!(
        (
            report.starvation().drain_only,
            report.failures(starved).len()
        ),
        (0, 1)
    );
    report.workers[0].connections[0].valid = 1;
    // With a connection unanswered, one with a long span in the window, and one starved only in the drain, every count differs, and only the drain's starvation spares the run.
    report.workers[1].connections[0].invalid = 0;
    let counters = &mut report.workers[0].connections[1];
    (counters.span_maximum, counters.span_window_maximum) = (3 * MS, 3 * MS);
    let starvation = report.starvation();
    assert_eq!(
        starvation,
        Starvation {
            connections: 4,
            starved: 3,
            unanswered: 1,
            long_span: 2,
            drain_only: 1,
            span_maximum: 4 * MS,
            wait_maximum: 5 * MS,
            wait_unanswered: true,
        }
    );
    assert_eq!(starvation.in_window(), 2);
    let record = report.record().unwrap();
    assert_eq!(
        value(&record, "connections_starved"),
        Measurement::Mean { value: 3.0 }
    );
    assert_eq!(
        value(&record, "starved_span_maximum"),
        Measurement::Quantile {
            quantile: 1.0,
            value: (4 * MS) as f64
        }
    );
    let extension = &record.extensions[EXTENSION];
    assert_eq!(
        (
            &extension["starvation"]["starved"],
            &extension["starvation"]["unanswered"],
            &extension["starvation"]["long_span"],
            &extension["starvation"]["drain_only"],
            &extension["starvation"]["span_maximum_ns"],
        ),
        (&json!(3), &json!(1), &json!(2), &json!(1), &json!(4 * MS))
    );
    let details = extension["connection_details"].as_array().unwrap();
    let flags = |index: usize| (&details[index]["starved"], &details[index]["drain_only"]);
    assert_eq!(flags(0), (&json!(true), &json!(true)));
    assert_eq!(flags(1), (&json!(true), &json!(false)));
    assert_eq!(flags(2), (&json!(true), &json!(false)));
    assert_eq!(flags(3), (&json!(false), &json!(false)));
    assert_eq!(report.failures(starved), [report.starved().unwrap()]);
    // A limit shorter than the median round trip, 999.9 µs, would flag a fair server, and the reason says so; one as long as it does not.
    report.starved_limit = 0.05;
    let reason = report.starved().unwrap();
    assert!(reason.contains(
        "; the limit is shorter than the median round trip, 999.90 µs, so even a fair server would exceed it: lengthen the window or raise `--starved-limit`; "
    ), "{reason}");
    report.starved_limit = 0.099_99;
    assert_eq!(report.span_limit(), 999_900);
    assert!(!report.starved().unwrap().contains("median round trip"));
    report.starved_limit = 0.25;
    // A saturated client sends and reads late, so its own delays may have lengthened the spans and waits, and the reason says so.
    report.busy_limit = 0.05;
    assert!(!report.saturation().is_empty());
    assert!(report.starved().unwrap().ends_with(
        "; the client was saturated, so its own delays, such as its schedule lag, may have lengthened these spans and waits"
    ));
}
