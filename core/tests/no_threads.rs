//! A process can have all the threads that it may have. Its service goes on then, and so must
//! this library.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::thread::Builder;

use hitari_core::{Follower, State};

fn main() {
    // No thread gets a stack of this size. SAFETY: there is only one thread yet.
    unsafe { std::env::set_var("RUST_MIN_STACK", (1_u64 << 60).to_string()) };
    assert!(Builder::new().spawn(|| ()).is_err());

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    // The address has a name, as in a cluster, so it has to be looked up.
    let url = format!("http://localhost:{}", listener.local_addr().unwrap().port());
    let control = Builder::new().stack_size(1 << 20).spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut length = 0;
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            if let Some(value) = line.to_lowercase().strip_prefix("content-length:") {
                length = value.trim().parse().unwrap();
            }
            if line.trim().is_empty() {
                break;
            }
        }
        reader.read_exact(&mut vec![0; length]).unwrap();
        let answer = r#"{"overrides": [{"name": "x", "uid": "x", "endsIn": 60}]}"#;
        let length = answer.len();
        let head = format!("HTTP/1.1 200 OK\r\ncontent-length: {length}\r\n\r\n");
        stream.write_all((head + answer).as_bytes()).unwrap();
    });

    let state = State::new("shop", &[]);
    let mut follower = Follower::new(&state, &url, "1".into());
    assert!(follower.ask(&state).unwrap());
    assert_eq!(state.overrides().len(), 1);
    control.unwrap().join().unwrap();
}
