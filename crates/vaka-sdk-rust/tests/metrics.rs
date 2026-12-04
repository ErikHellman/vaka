//! Custom metrics against a tiny fake server (own process: the SDK client is global).

use serde_json::Value;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use vaka_sdk::metrics;

fn fake_server() -> (String, Arc<Mutex<Vec<Value>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = format!("http://{}", listener.local_addr().unwrap());
    let items = Arc::new(Mutex::new(Vec::new()));
    let out = items.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut r = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            if r.read_line(&mut line).is_err() || line.is_empty() {
                continue;
            }
            let mut len = 0;
            loop {
                let mut h = String::new();
                r.read_line(&mut h).unwrap();
                let h = h.trim_end();
                if h.is_empty() {
                    break;
                }
                if let Some((k, v)) = h.split_once(':') {
                    if k.trim().eq_ignore_ascii_case("content-length") {
                        len = v.trim().parse().unwrap_or(0);
                    }
                }
            }
            let mut body = vec![0; len];
            r.read_exact(&mut body).unwrap();
            if let Ok(v) = serde_json::from_slice::<Value>(&body) {
                if let Some(a) = v["items"].as_array() {
                    items.lock().unwrap().extend(a.iter().cloned());
                }
            }
            let resp = r#"{"accepted":0,"rejected":[]}"#;
            let _ = write!(stream, "HTTP/1.1 202 Accepted\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp}", resp.len());
        }
    });
    (addr, out)
}

#[test]
fn metrics_aggregated_and_sent_on_flush() {
    // Before init: no-ops.
    metrics::count("before.init", 1.0, &[]);

    let (endpoint, items) = fake_server();
    let _guard = vaka_sdk::init(vaka_sdk::Config {
        key: "vk_test".into(),
        endpoint,
        release: Some("1.2.3".into()),
        environment: "test".into(),
        sessions: false,
        capture_panics: false,
        metrics_flush_interval: Duration::from_secs(60),
        ..Default::default()
    });
    metrics::count("checkout.completed", 1.0, &[("region", "eu")]);
    metrics::count("checkout.completed", 2.0, &[("region", "eu")]);
    metrics::count("checkout.completed", 1.0, &[("region", "us")]);
    for v in [10.0, 20.0, 30.0] {
        metrics::distribution("db.query", v, Some("millisecond"), &[]);
    }
    metrics::gauge("queue.depth", 5.0, None, &[]);
    metrics::gauge("queue.depth", 3.0, None, &[]);
    metrics::set("active.accounts", "a", &[]);
    metrics::set("active.accounts", "a", &[]);
    metrics::set("active.accounts", "b", &[]);
    metrics::set("active.ids", 42, &[]);
    metrics::count("bad name!", 1.0, &[]);
    let r = metrics::timing("job.run", &[("kind", "import")], || 7);
    assert_eq!(r, 7);
    assert!(vaka_sdk::flush(Duration::from_secs(5)));

    let items = items.lock().unwrap();
    let m: Vec<&Value> = items.iter().filter(|i| i["type"] == "metric").collect();
    let by = |name: &str, region: Option<&str>| -> Vec<&Value> {
        m.iter().copied().filter(|i| i["name"] == name && region.is_none_or(|r| i["tags"]["region"] == r)).collect()
    };
    let eu = by("checkout.completed", Some("eu"));
    assert_eq!(eu.len(), 1);
    assert_eq!(eu[0]["kind"], "counter");
    assert_eq!(eu[0]["value"], 3.0);
    assert_eq!(by("checkout.completed", Some("us"))[0]["value"], 1.0);

    let d = by("db.query", None)[0];
    assert_eq!(d["kind"], "distribution");
    assert_eq!(d["unit"], "millisecond");
    assert_eq!(d["count"], 3);
    assert_eq!(d["sum"], 60.0);
    assert_eq!(d["min"], 10.0);
    assert_eq!(d["max"], 30.0);
    assert_eq!(d["values"], serde_json::json!([10.0, 20.0, 30.0]));
    assert!(d.get("tags").is_none() && d.get("trace_id").is_none());

    let g = by("queue.depth", None)[0];
    assert_eq!(g["kind"], "gauge");
    assert_eq!((g["value"].as_f64(), g["count"].as_u64(), g["sum"].as_f64(), g["min"].as_f64(), g["max"].as_f64()), (Some(3.0), Some(2), Some(8.0), Some(3.0), Some(5.0)));
    assert!(g.get("unit").is_none());

    let s = by("active.accounts", None)[0];
    assert_eq!(s["kind"], "set");
    let mut vals: Vec<&str> = s["values"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
    vals.sort();
    assert_eq!(vals, ["a", "b"]);
    assert_eq!(by("active.ids", None)[0]["values"], serde_json::json!(["42"]));

    let t = by("job.run", None)[0];
    assert_eq!(t["kind"], "distribution");
    assert_eq!(t["unit"], "millisecond");
    assert_eq!(t["count"], 1);
    assert_eq!(t["tags"]["kind"], "import");

    assert!(by("bad name!", None).is_empty());
    assert!(by("before.init", None).is_empty());
    assert_eq!(d["release"], "1.2.3");
    assert_eq!(d["environment"], "test");
    assert!(d["timestamp"].as_i64().unwrap() > 0);
}
