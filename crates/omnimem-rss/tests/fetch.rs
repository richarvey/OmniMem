//! Fetching against a listener on loopback: conditional requests, the byte
//! cap, redirects followed and refused, and what a failure of each kind is
//! reported as. Nothing here leaves the machine.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use omnimem_rss::{FeedFetch, FeedValidators, Fetcher, is_public_host, page_text};

const ETAG: &str = "\"feed-v7\"";
const MODIFIED: &str = "Tue, 24 Nov 2026 09:00:00 GMT";

fn atom(entries: usize) -> String {
    let mut feed = String::from(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<feed xmlns=\"http://www.w3.org/2005/Atom\">\n\
         <title>Harbour Notes</title><id>urn:harbour-notes</id><updated>2026-11-24T09:00:00Z</updated>\n",
    );
    for n in 0..entries {
        feed.push_str(&format!(
            "<entry><title>Tide table {n}</title><id>urn:harbour-notes:{n}</id>\
             <link href=\"https://harbour.example/notes/{n}\"/><updated>2026-11-24T09:00:00Z</updated>\
             <summary>High water at Dover, entry {n}.</summary></entry>\n"
        ));
    }
    feed.push_str("</feed>\n");
    feed
}

/// A request as the server saw it: its path and its headers, lower-cased.
#[derive(Clone, Debug)]
struct Seen {
    path: String,
    headers: Vec<(String, String)>,
}

impl Seen {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }
}

struct Server {
    base: String,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl Server {
    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    fn seen(&self, path: &str) -> Vec<Seen> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .filter(|s| s.path == path)
            .cloned()
            .collect()
    }
}

fn respond(status: &str, headers: &[(&str, &str)], body: &[u8]) -> Vec<u8> {
    let mut out = format!(
        "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n",
        body.len()
    );
    for (name, value) in headers {
        out.push_str(&format!("{name}: {value}\r\n"));
    }
    out.push_str("\r\n");
    let mut out = out.into_bytes();
    out.extend_from_slice(body);
    out
}

/// One connection at a time, on a port the system picks.
fn serve() -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let origin = base.clone();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let Ok(clone) = stream.try_clone() else {
                continue;
            };
            let mut reader = BufReader::new(clone);
            let mut request = String::new();
            if reader.read_line(&mut request).is_err() {
                continue;
            }
            let mut headers = Vec::new();
            loop {
                let mut line = String::new();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) if line.trim().is_empty() => break,
                    Ok(_) => {
                        if let Some((name, value)) = line.split_once(':') {
                            headers
                                .push((name.trim().to_ascii_lowercase(), value.trim().to_owned()));
                        }
                    }
                }
            }
            let path = request.split_whitespace().nth(1).unwrap_or("/").to_owned();
            let seen = Seen {
                path: path.clone(),
                headers,
            };
            let conditional = seen.header("if-none-match").is_some()
                || seen.header("if-modified-since").is_some();
            record.lock().unwrap().push(seen);
            let redirect = |to: &str| respond("302 Found", &[("location", to)], b"");
            let reply = match path.as_str() {
                "/feed.xml" if conditional => respond("304 Not Modified", &[], b""),
                "/feed.xml" => respond(
                    "200 OK",
                    &[
                        ("content-type", "application/atom+xml"),
                        ("etag", ETAG),
                        ("last-modified", MODIFIED),
                    ],
                    atom(2).as_bytes(),
                ),
                "/unchanged" => respond("304 Not Modified", &[], b""),
                "/odd-validators.xml" => {
                    let long = format!("\"{}\"", "v".repeat(600));
                    respond(
                        "200 OK",
                        &[("etag", &long), ("last-modified", "   ")],
                        atom(1).as_bytes(),
                    )
                }
                "/big-feed.xml" => respond("200 OK", &[], atom(400).as_bytes()),
                "/page" => respond(
                    "200 OK",
                    &[("content-type", "text/html; charset=utf-8")],
                    b"<html><head><style>p{}</style><script>var x = 1;</script></head>\
                      <body><h1>Tide tables</h1><p>High &amp; low water at <b>Dover</b>.</p></body></html>",
                ),
                "/big-page" => {
                    let body = format!("<p>{}</p>", "tide ".repeat(2_000));
                    respond("200 OK", &[], body.as_bytes())
                }
                "/latin1" => respond("200 OK", &[], b"<p>caf\xe9 by the quay</p>"),
                "/missing" => respond("404 Not Found", &[], b"<p>no such page</p>"),
                "/broken" => respond("500 Internal Server Error", &[], b"oops"),
                "/hop/0" => redirect(&format!("{origin}/page")),
                "/to-file" => redirect("file:///etc/passwd"),
                hop if hop.starts_with("/hop/") => {
                    let left: usize = hop.trim_start_matches("/hop/").parse().unwrap_or(0);
                    redirect(&format!("{origin}/hop/{}", left.saturating_sub(1)))
                }
                _ => respond("200 OK", &[], b"hello"),
            };
            let _ = stream.write_all(&reply);
            let _ = stream.flush();
        }
    });
    Server { base, seen }
}

/// A fetcher that may reach the test server: only the private-host check is
/// relaxed, and every other check still applies.
fn lenient(max_bytes: usize) -> Fetcher {
    Fetcher::with_private_hosts(max_bytes, true).unwrap()
}

#[test]
fn a_feed_is_asked_for_again_with_what_its_server_said_last_time() {
    let server = serve();
    let fetcher = lenient(1024 * 1024);
    let url = server.url("/feed.xml");

    let FeedFetch::Changed(feed, validators) = fetcher
        .fetch_feed_since(&url, &FeedValidators::default())
        .unwrap()
    else {
        panic!("a first fetch has nothing to be unchanged since");
    };
    assert_eq!(feed.entries.len(), 2);
    assert_eq!(feed.title.as_ref().unwrap().content, "Harbour Notes");
    assert_eq!(
        validators,
        FeedValidators {
            etag: Some(ETAG.to_owned()),
            last_modified: Some(MODIFIED.to_owned()),
        }
    );
    assert!(!validators.is_empty() && FeedValidators::default().is_empty());

    // Sent back, both of them, and the server says nothing has changed.
    assert!(matches!(
        fetcher.fetch_feed_since(&url, &validators).unwrap(),
        FeedFetch::Unchanged
    ));
    // Either alone is enough to ask with.
    let only_modified = FeedValidators {
        etag: None,
        last_modified: Some(MODIFIED.to_owned()),
    };
    assert!(matches!(
        fetcher.fetch_feed_since(&url, &only_modified).unwrap(),
        FeedFetch::Unchanged
    ));

    let seen = server.seen("/feed.xml");
    assert_eq!(seen.len(), 3);
    assert_eq!(seen[0].header("if-none-match"), None);
    assert_eq!(seen[0].header("if-modified-since"), None);
    assert_eq!(seen[1].header("if-none-match"), Some(ETAG));
    assert_eq!(seen[1].header("if-modified-since"), Some(MODIFIED));
    assert_eq!(seen[2].header("if-none-match"), None);
    assert_eq!(seen[2].header("if-modified-since"), Some(MODIFIED));
    // A feed is fetched as a feed reader, saying which.
    let agent = seen[0].header("user-agent").unwrap();
    assert!(
        agent.starts_with("omnimem/") && agent.ends_with("(RSS reader)"),
        "{agent}"
    );
    assert!(
        seen[0]
            .header("accept")
            .unwrap()
            .contains("application/atom+xml")
    );
}

#[test]
fn a_not_modified_answer_to_an_unconditional_fetch_is_an_error_not_an_empty_feed() {
    let server = serve();
    let fetcher = lenient(1024 * 1024);
    let error = fetcher.fetch_feed(&server.url("/unchanged")).unwrap_err();
    assert_eq!(error, "HTTP 304 Not Modified");
    assert_eq!(fetcher.fetch_page_content(&server.url("/unchanged")), None);
    // The plain fetch of a feed that is there gives the feed.
    let feed = fetcher.fetch_feed(&server.url("/feed.xml")).unwrap();
    assert_eq!(feed.entries.len(), 2);
}

#[test]
fn validators_too_long_or_empty_to_send_back_are_not_kept() {
    let server = serve();
    let fetched = lenient(1024 * 1024)
        .fetch_feed_since(
            &server.url("/odd-validators.xml"),
            &FeedValidators::default(),
        )
        .unwrap();
    let FeedFetch::Changed(feed, validators) = fetched else {
        panic!("the feed was sent whole");
    };
    assert_eq!(feed.entries.len(), 1);
    assert!(validators.is_empty(), "{validators:?}");
}

#[test]
fn a_body_is_read_up_to_the_byte_cap_and_no_further() {
    let server = serve();
    // A page past the cap is cut there: what was read is still text.
    let capped = lenient(600);
    let text = capped.fetch_page_content(&server.url("/big-page")).unwrap();
    assert!(text.starts_with("tide tide tide"), "{text}");
    assert!(text.len() <= 600, "{}", text.len());
    assert!(text.len() > 500, "{}", text.len());
    // Under the cap, it is the whole page.
    let whole = lenient(64 * 1024)
        .fetch_page_content(&server.url("/big-page"))
        .unwrap();
    assert_eq!(whole.split(' ').count(), 2_000);

    // A feed cut short is no longer a feed, and says so rather than
    // giving the entries that happened to fit.
    let error = capped.fetch_feed(&server.url("/big-feed.xml")).unwrap_err();
    assert!(!error.is_empty());
    assert!(!error.contains("Tide table"), "{error}");
    assert_eq!(
        lenient(1024 * 1024)
            .fetch_feed(&server.url("/big-feed.xml"))
            .unwrap()
            .entries
            .len(),
        400
    );
    // A cap of nothing reads nothing, and that isn't an error for a page.
    assert_eq!(
        lenient(0)
            .fetch_page_content(&server.url("/page"))
            .as_deref(),
        Some("")
    );
}

#[test]
fn a_page_comes_back_as_its_text_asked_for_as_a_browser_would() {
    let server = serve();
    let fetcher = lenient(64 * 1024);
    assert_eq!(
        fetcher.fetch_page_content(&server.url("/page")).as_deref(),
        Some("Tide tables High & low water at Dover .")
    );
    let seen = server.seen("/page");
    assert!(
        seen[0]
            .header("user-agent")
            .unwrap()
            .starts_with("Mozilla/5.0")
    );
    assert_eq!(
        seen[0].header("accept"),
        Some("text/html,application/xhtml+xml")
    );
    assert_eq!(seen[0].header("accept-language"), Some("en-GB,en;q=0.9"));
    // Bytes that aren't UTF-8 are replaced, not refused.
    let latin = fetcher.fetch_page_content(&server.url("/latin1")).unwrap();
    assert!(
        latin.starts_with("caf") && latin.ends_with("by the quay"),
        "{latin}"
    );
    assert_eq!(page_text("<p>caf&#233; &amp; quay</p>"), "café & quay");
}

#[test]
fn failures_are_reported_by_status_and_a_page_that_fails_is_simply_absent() {
    let server = serve();
    let fetcher = lenient(64 * 1024);
    assert_eq!(
        fetcher.fetch_feed(&server.url("/missing")).unwrap_err(),
        "HTTP 404 Not Found"
    );
    assert_eq!(
        fetcher.fetch_feed(&server.url("/broken")).unwrap_err(),
        "HTTP 500 Internal Server Error"
    );
    assert_eq!(fetcher.fetch_page_content(&server.url("/missing")), None);
    assert_eq!(fetcher.fetch_page_content(&server.url("/broken")), None);
    // A page where a feed should be doesn't parse as one.
    assert!(fetcher.fetch_feed(&server.url("/page")).is_err());

    // What isn't a web address is refused before anything is sent.
    for bad in [
        "not a url",
        "",
        "ftp://harbour.example/feed.xml",
        "file:///etc/passwd",
    ] {
        assert!(fetcher.fetch_feed(bad).is_err(), "{bad:?}");
        assert_eq!(fetcher.fetch_page_content(bad), None, "{bad:?}");
    }
    let scheme = fetcher
        .fetch_feed("ftp://harbour.example/feed.xml")
        .unwrap_err();
    assert!(scheme.contains("non-HTTP URL scheme"), "{scheme}");

    // A port nothing is listening on: an error, promptly, not a hang.
    let closed = {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        format!("http://{}/feed.xml", listener.local_addr().unwrap())
    };
    let started = std::time::Instant::now();
    assert!(fetcher.fetch_feed(&closed).is_err());
    assert_eq!(fetcher.fetch_page_content(&closed), None);
    assert!(started.elapsed() < std::time::Duration::from_secs(20));
}

#[test]
fn redirects_are_followed_a_few_deep_and_each_hop_is_checked() {
    let server = serve();
    let fetcher = lenient(64 * 1024);
    // Four hops and the page at the end of them.
    assert_eq!(
        fetcher.fetch_page_content(&server.url("/hop/3")).as_deref(),
        Some("Tide tables High & low water at Dover .")
    );
    assert_eq!(server.seen("/page").len(), 1);
    // A chain past the limit is given up on, and the page never asked for.
    let error = fetcher.fetch_feed(&server.url("/hop/5")).unwrap_err();
    assert!(error.contains("more than 5 redirects"), "{error}");
    assert_eq!(server.seen("/page").len(), 1);
    assert_eq!(fetcher.fetch_page_content(&server.url("/hop/9")), None);

    // A redirect out of HTTP is never followed, whatever the host check
    // allows: there is no feed and no page at the end of it.
    assert!(fetcher.fetch_feed(&server.url("/to-file")).is_err());
    assert_eq!(fetcher.fetch_page_content(&server.url("/to-file")), None);
    assert_eq!(server.seen("/to-file").len(), 2);
}

#[test]
fn a_fetcher_made_the_ordinary_way_will_not_call_this_machine() {
    let server = serve();
    // Whatever RSS_ALLOW_PRIVATE_HOSTS says where the tests run, a fetcher
    // told to refuse private hosts refuses loopback, by address and by name.
    let strict = Fetcher::with_private_hosts(64 * 1024, false).unwrap();
    for url in [
        server.url("/feed.xml"),
        server.url("/feed.xml").replace("127.0.0.1", "localhost"),
        "http://[::1]:9/feed.xml".to_owned(),
        "http://10.0.0.7/feed.xml".to_owned(),
        "http://169.254.169.254/latest/meta-data/".to_owned(),
        "http://[::ffff:127.0.0.1]/feed.xml".to_owned(),
    ] {
        let error = strict.fetch_feed(&url).unwrap_err();
        assert!(error.contains("refusing host"), "{url}: {error}");
        assert_eq!(strict.fetch_page_content(&url), None, "{url}");
    }
    assert!(server.seen("/feed.xml").is_empty(), "nothing was sent");

    // The default reads the setting; unset, it is the strict one.
    let default = Fetcher::new(64 * 1024).unwrap();
    let allowed = omnimem_core::env::var("RSS_ALLOW_PRIVATE_HOSTS")
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "true" | "1" | "yes"));
    let fetched = default.fetch_feed(&server.url("/feed.xml"));
    if allowed {
        assert_eq!(fetched.unwrap().entries.len(), 2);
    } else {
        assert!(fetched.unwrap_err().contains("refusing host"));
        assert!(server.seen("/feed.xml").is_empty());
    }
}

#[test]
fn an_address_is_public_only_when_no_reading_of_it_is_private() {
    for private in [
        " 127.0.0.1 ",
        "[::ffff:192.168.0.1]",
        "::ffff:10.1.2.3",
        "100.127.255.254",
        "0.1.2.3",
        "192.0.2.10",
        "198.51.100.7",
        "sub.domain.LOCALHOST",
        "[]",
        "   ",
    ] {
        assert!(!is_public_host(private), "{private:?}");
    }
    for public in ["93.184.215.14", "100.128.0.1", "[2001:4860:4860::8888]"] {
        assert!(is_public_host(public), "{public:?}");
    }
}
