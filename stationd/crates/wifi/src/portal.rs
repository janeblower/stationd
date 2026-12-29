//! The setup page on the setup network: plain HTTP on port 80, as a
//! phone's captive portal check expects, with nothing on it but picking a
//! Wi-Fi network. Only someone who joined the setup network, whose
//! password is on the clock, can reach it.

use std::fmt::Write as _;
use std::net::SocketAddr;
use std::time::Duration;

use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};

use crate::ap::AP_IP;
use crate::change::Change;
use crate::task::{Ask, Job, Mode, State};
use stationd_helpers::http_server::{Request, Response, read_request, write_response};
use stationd_helpers::journal::log;

const PORT: u16 = 80;
const IO_TIMEOUT: Duration = Duration::from_secs(15);
/// For the answer to reach the phone before the setup network goes down.
const FAREWELL: Duration = Duration::from_secs(1);

/// Serves the page until aborted.
pub async fn serve(state: watch::Receiver<State>, jobs: mpsc::UnboundedSender<Job>) {
    let listener = match TcpListener::bind(SocketAddr::from((AP_IP, PORT))).await {
        Ok(listener) => listener,
        Err(err) => return log(format_args!("wifi: setup page: {err}")),
    };
    loop {
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            Err(err) => {
                log(format_args!("wifi: setup page: {err}"));
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
        };
        let answered = connection(stream, state.clone(), jobs.clone());
        tokio::spawn(tokio::time::timeout(IO_TIMEOUT, answered));
    }
}

async fn connection(
    mut stream: TcpStream,
    state: watch::Receiver<State>,
    jobs: mpsc::UnboundedSender<Job>,
) {
    let Ok(req) = read_request(&mut stream).await else {
        return;
    };
    let now = state.borrow().clone();
    let (resp, change) = handle(&req, &now);
    // A redirect may be the phone's own check, with nobody at the page.
    if resp.status == 200 {
        let _ = jobs.send(Job::PageUsed);
    }
    if write_response(&mut stream, &resp).await.is_ok() {
        let _ = stream.shutdown().await;
    }
    if let Some(change) = change {
        tokio::time::sleep(FAREWELL).await;
        let _ = jobs.send(Job::Ask(Ask::Change(change)));
    }
}

/// The page, the answer to its form with the switch to make, or a redirect
/// to the page for any other address a phone tries.
fn handle(req: &Request, state: &State) -> (Response, Option<Change>) {
    let ours = req
        .header("host")
        .is_some_and(|h| h.split(':').next() == Some(&AP_IP.to_string()));
    let path = req.path.split('?').next().unwrap_or_default();
    match (req.method.as_str(), path) {
        ("GET", "/") if ours => (page(state, None), None),
        ("POST", "/connect") if ours => match chosen(&req.body) {
            Ok((ssid, change)) => (connecting(&ssid), Some(change)),
            Err(err) => (page(state, Some(&err)), None),
        },
        _ => {
            let to = format!("http://{AP_IP}/");
            let redirect = Response::new(302, "text/plain; charset=utf-8", "");
            (redirect.with_header("Location", to), None)
        }
    }
}

/// The network filled in, by name, and the switch to it.
fn chosen(body: &[u8]) -> Result<(String, Change), String> {
    let form = form(body);
    let field = |name: &str| {
        form.iter()
            .find(|(k, v)| k == name && !v.is_empty())
            .map(|(_, v)| v.clone())
    };
    let ssid = field("other")
        .or_else(|| field("ssid"))
        .ok_or("Выберите сеть или впишите её имя")?;
    let change = Change::Save {
        id: None,
        ssid: ssid.clone(),
        password: Some(field("password").unwrap_or_default()),
        priority: None,
        connect: true,
    };
    change.check()?;
    Ok((ssid, change))
}

fn connecting(ssid: &str) -> Response {
    html(&format!(
        "<h1>Подключаюсь к «{}»</h1><p>Точка настройки сейчас выключится. Если \
         подключиться не выйдет, она появится снова примерно через минуту — \
         подключитесь к ней ещё раз и проверьте пароль.</p>",
        escape(ssid)
    ))
}

fn html(body: &str) -> Response {
    let mut page = String::from(
        "<!doctype html><html lang=\"ru\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <title>Настройка Wi-Fi</title><style>\
         body{font:16px system-ui,sans-serif;max-width:28em;margin:1.5em auto;padding:0 1em}\
         label{display:block;margin:.6em 0}input,select,button{font:inherit;width:100%;\
         box-sizing:border-box;padding:.5em;margin-top:.2em}button{margin-top:1em}\
         .bad{color:#b00}.hint{color:#666;font-size:.9em}</style></head><body>",
    );
    page.push_str(body);
    page.push_str("</body></html>");
    Response::new(200, "text/html; charset=utf-8", page).with_header("Cache-Control", "no-store")
}

fn page(state: &State, error: Option<&str>) -> Response {
    let mut body = String::from("<h1>Wi-Fi колонки</h1>");
    for problem in error.into_iter().chain(state.note.as_deref()) {
        let _ = write!(body, "<p class=\"bad\">{}</p>", escape(problem));
    }
    if state.mode != Mode::Setup {
        body.push_str(
            "<p>Колонка сейчас пробует подключиться. Обновите страницу через минуту.</p>",
        );
    }
    body.push_str("<form method=\"post\" action=\"/connect\"><label>Сеть<select name=\"ssid\">");
    for seen in &state.seen {
        let _ = write!(
            body,
            "<option value=\"{0}\">{0} ({1} дБм{2})</option>",
            escape(&seen.ssid),
            seen.signal,
            if seen.secured {
                ""
            } else {
                ", открытая"
            }
        );
    }
    body.push_str(
        "</select></label><label>или имя сети вручную<input name=\"other\" \
         autocapitalize=\"off\" autocomplete=\"off\"></label><label>Пароль<input \
         name=\"password\" type=\"password\" autocomplete=\"off\"></label>\
         <p class=\"hint\">Пустой пароль — открытая сеть.</p>\
         <button type=\"submit\">Подключить</button></form>",
    );
    html(&body)
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// `application/x-www-form-urlencoded`, as UTF-8.
fn form(body: &[u8]) -> Vec<(String, String)> {
    body.split(|b| *b == b'&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let mut kv = pair.splitn(2, |b| *b == b'=');
            let key = decode(kv.next().unwrap_or_default());
            let value = decode(kv.next().unwrap_or_default());
            (key, value)
        })
        .collect()
}

fn decode(text: &[u8]) -> String {
    let mut out = Vec::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        let byte = match text[i] {
            b'+' => b' ',
            b'%' => match text
                .get(i + 1..i + 3)
                .and_then(|h| std::str::from_utf8(h).ok())
                .and_then(|h| u8::from_str_radix(h, 16).ok())
            {
                Some(v) => {
                    i += 2;
                    v
                }
                None => b'%',
            },
            b => b,
        };
        out.push(byte);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use tokio::io::AsyncReadExt;

    use super::*;
    use crate::wpa::Seen;

    fn req(method: &str, path: &str, host: &str, body: &str) -> Request {
        Request {
            method: method.into(),
            path: path.into(),
            headers: vec![("Host".into(), host.into())],
            body: body.as_bytes().to_vec(),
            ..Request::default()
        }
    }

    fn setup() -> State {
        State {
            mode: Mode::Setup,
            note: None,
            password: None,
            seen: vec![Seen {
                ssid: "<Дом>".into(),
                signal: -40,
                quality: 100,
                freq: 2412,
                secured: true,
            }],
        }
    }

    fn body(resp: &Response) -> String {
        String::from_utf8(resp.body.clone()).unwrap()
    }

    #[test]
    fn every_other_address_is_sent_to_the_page() {
        for (path, host) in [
            ("/generate_204", "connectivitycheck.gstatic.com"),
            ("/hotspot-detect.html", "captive.apple.com"),
            ("/anything", "10.42.0.1"),
        ] {
            let (resp, change) = handle(&req("GET", path, host, ""), &setup());
            assert_eq!((resp.status, change), (302, None), "{path}");
            assert!(
                resp.headers
                    .contains(&("Location", "http://10.42.0.1/".into()))
            );
        }
        let (page, _) = handle(&req("GET", "/", "10.42.0.1", ""), &setup());
        assert_eq!(page.status, 200);
        assert!(body(&page).contains("&lt;Дом&gt; (-40 дБм)"), "escaped");
    }

    #[test]
    fn the_form_asks_for_a_switch() {
        let form = "ssid=%3C%D0%94%D0%BE%D0%BC%3E&other=&password=pass+word%21";
        let (resp, change) = handle(&req("POST", "/connect", "10.42.0.1:80", form), &setup());
        assert_eq!(resp.status, 200);
        assert!(body(&resp).contains("Подключаюсь к «&lt;Дом&gt;»"));
        assert_eq!(
            change,
            Some(Change::Save {
                id: None,
                ssid: "<Дом>".into(),
                password: Some("pass word!".into()),
                priority: None,
                connect: true,
            })
        );
        for (form, said) in [
            ("other=Cafe&password=short", "от 8 до 63"),
            ("other=&password=", "впишите её имя"),
        ] {
            let (resp, change) = handle(&req("POST", "/connect", "10.42.0.1", form), &setup());
            assert_eq!(change, None);
            assert!(body(&resp).contains(said));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_phone_gets_its_answer_before_the_switch() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut phone = TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let (stream, _) = listener.accept().await.unwrap();
        let (_tx, state) = watch::channel(setup());
        let (jobs, mut asked) = mpsc::unbounded_channel();
        tokio::spawn(connection(stream, state, jobs));
        let form = "ssid=Cafe&password=";
        let request = format!(
            "POST /connect HTTP/1.1\r\nHost: 10.42.0.1\r\nContent-Length: {}\r\n\r\n{form}",
            form.len()
        );
        phone.write_all(request.as_bytes()).await.unwrap();
        assert!(matches!(asked.recv().await, Some(Job::PageUsed)));
        let mut answer = String::new();
        phone.read_to_string(&mut answer).await.unwrap();
        assert!(answer.contains("Подключаюсь к «Cafe»"));
        assert!(asked.try_recv().is_err(), "still up");
        assert!(matches!(asked.recv().await, Some(Job::Ask(Ask::Change(_)))));
    }
}
