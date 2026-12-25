//! On-demand IPv4 UPnP MediaServer discovery and ContentDirectory browsing.
use roxmltree::{Document, Node};
use std::{
    collections::BTreeSet,
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket},
    time::{Duration, Instant},
};
use url::{Host, Url};

const MEDIA_SERVER: &str = "urn:schemas-upnp-org:device:MediaServer:1";
const CONTENT_DIRECTORY: &str = "urn:schemas-upnp-org:service:ContentDirectory:";
const RESPONSE_LIMIT: u64 = 2 * 1024 * 1024;

#[derive(Clone)]
pub struct Item {
    pub title: String,
    pub target: Target,
}

#[derive(Clone)]
pub enum Target {
    Server(Url),
    Folder(Service, String),
    Media(Url),
}

#[derive(Clone)]
pub struct Service {
    control: Url,
    kind: String,
}

#[derive(Default)]
pub struct Browser {
    pub items: Vec<Item>,
    pub parents: Vec<Vec<Item>>,
    pub busy: bool,
    pub status: String,
    pub request: u64,
}

pub fn discover() -> Result<Vec<Item>, String> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).map_err(|e| e.to_string())?;
    socket.set_multicast_ttl_v4(2).map_err(|e| e.to_string())?;
    let request = format!(
        "M-SEARCH * HTTP/1.1\r\nHOST: 239.255.255.250:1900\r\nMAN: \"ssdp:discover\"\r\nMX: 2\r\nST: {MEDIA_SERVER}\r\n\r\n"
    );
    let group = SocketAddr::from(([239, 255, 255, 250], 1900));
    socket
        .send_to(request.as_bytes(), group)
        .map_err(|e| e.to_string())?;
    let deadline = Instant::now() + Duration::from_millis(2500);
    let mut buffer = [0; 8192];
    let mut servers = BTreeSet::new();
    while servers.len() < 24 {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            break;
        };
        socket
            .set_read_timeout(Some(remaining.max(Duration::from_millis(1))))
            .map_err(|e| e.to_string())?;
        match socket.recv_from(&mut buffer) {
            Ok((size, sender)) => {
                if let Some(url) = response_location(&buffer[..size], sender.ip()) {
                    servers.insert(url);
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                ) =>
            {
                break;
            }
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(servers
        .into_iter()
        .map(|url| Item {
            title: format!("Media server · {}", url.authority()),
            target: Target::Server(url),
        })
        .collect())
}

fn response_location(bytes: &[u8], sender: IpAddr) -> Option<Url> {
    let IpAddr::V4(ip) = sender else { return None };
    if !(ip.is_private() || ip.is_link_local() || ip.is_loopback()) {
        return None;
    }
    let text = std::str::from_utf8(bytes).ok()?;
    let mut lines = text.lines();
    let status = lines.next()?;
    if !status.starts_with("HTTP/1.") || status.split_ascii_whitespace().nth(1) != Some("200") {
        return None;
    }
    let mut location = None;
    let mut service = None;
    for line in lines {
        if line.trim().is_empty() {
            break;
        }
        if let Some((key, value)) = line.split_once(':') {
            if key.eq_ignore_ascii_case("st") {
                service = Some(value.trim());
            }
            if key.eq_ignore_ascii_case("location") {
                location = Url::parse(value.trim()).ok();
            }
        }
    }
    let url = location?;
    (service == Some(MEDIA_SERVER) && same_device(&url, Host::Ipv4(ip))).then_some(url)
}

fn same_device(candidate: &Url, host: Host<&str>) -> bool {
    matches!(candidate.scheme(), "http" | "https")
        && candidate.host() == Some(host)
        && candidate.username().is_empty()
        && candidate.password().is_none()
        && candidate.fragment().is_none()
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(4)))
        .build()
        .into()
}

fn body(response: &mut ureq::http::Response<ureq::Body>) -> Result<String, String> {
    if !response.status().is_success() {
        return Err(format!(
            "The media server answered with HTTP {}.",
            response.status().as_u16()
        ));
    }
    response
        .body_mut()
        .with_config()
        .limit(RESPONSE_LIMIT)
        .read_to_string()
        .map_err(|error| error.to_string())
}

fn document(text: &str) -> Result<Document<'_>, String> {
    Document::parse_with_options(
        text,
        roxmltree::ParsingOptions {
            nodes_limit: 36_000,
            ..Default::default()
        },
    )
    .map_err(|_| "The media server returned invalid XML.".into())
}

fn child<'a>(parent: Node<'a, '_>, name: &str) -> Option<&'a str> {
    parent
        .children()
        .find(|node| node.has_tag_name(name))?
        .text()
}

fn service(location: &Url, description: &str) -> Result<(Service, Option<String>), String> {
    let doc = document(description)?;
    let base = child(doc.root_element(), "URLBase")
        .and_then(|text| location.join(text.trim()).ok())
        .filter(|url| location.host().is_some_and(|host| same_device(url, host)))
        .unwrap_or_else(|| location.clone());
    for node in doc
        .descendants()
        .filter(|node| node.has_tag_name("service"))
    {
        if let Some(kind) = child(node, "serviceType").map(str::trim)
            && kind
                .strip_prefix(CONTENT_DIRECTORY)
                .is_some_and(|version| matches!(version, "1" | "2" | "3" | "4"))
            && let Some(control) =
                child(node, "controlURL").and_then(|text| base.join(text.trim()).ok())
            && location
                .host()
                .is_some_and(|host| same_device(&control, host))
        {
            let title = node
                .parent()
                .and_then(|list| list.parent())
                .and_then(|device| child(device, "friendlyName"))
                .map(display_title);
            return Ok((
                Service {
                    control,
                    kind: kind.to_owned(),
                },
                title,
            ));
        }
    }
    Err("No usable ContentDirectory service was found.".into())
}

fn display_title(title: &str) -> String {
    title
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|c| !c.is_control())
        .take(200)
        .collect()
}

pub fn open(target: Target) -> Result<Vec<Item>, String> {
    let agent = agent();
    let (service, id) = match target {
        Target::Server(location) => {
            let mut response = agent
                .get(location.as_str())
                .call()
                .map_err(|error| error.to_string())?;
            let (service, _) = service(&location, &body(&mut response)?)?;
            (service, "0".to_owned())
        }
        Target::Folder(service, id) => (service, id),
        Target::Media(_) => return Err("Choose a network folder.".into()),
    };
    let mut items = Vec::new();
    let mut index = 0u32;
    for _ in 0..5 {
        let kind = &service.kind;
        let id = id
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        let xml = format!(
            r#"<?xml version="1.0"?><s:Envelope xmlns:s="http://schemas.xmlsoap.org/soap/envelope/" s:encodingStyle="http://schemas.xmlsoap.org/soap/encoding/"><s:Body><u:Browse xmlns:u="{kind}"><ObjectID>{id}</ObjectID><BrowseFlag>BrowseDirectChildren</BrowseFlag><Filter>*</Filter><StartingIndex>{index}</StartingIndex><RequestedCount>200</RequestedCount><SortCriteria></SortCriteria></u:Browse></s:Body></s:Envelope>"#
        );
        let mut response = agent
            .post(service.control.as_str())
            .header("Content-Type", "text/xml; charset=utf-8")
            .header("SOAPAction", format!("\"{kind}#Browse\""))
            .send(xml.as_bytes())
            .map_err(|error| error.to_string())?;
        let text = body(&mut response)?;
        let doc = document(&text)?;
        let result = doc
            .descendants()
            .find(|node| node.has_tag_name("BrowseResponse"))
            .ok_or("The media server did not return a browse result.")?;
        let number = |name| child(result, name).and_then(|s| s.trim().parse::<u32>().ok());
        if let Some(didl) = child(result, "Result").filter(|s| !s.trim().is_empty()) {
            items.extend(entries(&service, didl)?);
        }
        let count = number("NumberReturned").unwrap_or(0);
        index = index.saturating_add(count);
        if count == 0 || number("TotalMatches").is_none_or(|total| index >= total) {
            break;
        }
    }
    Ok(items)
}

fn entries(service: &Service, didl: &str) -> Result<Vec<Item>, String> {
    let doc = document(didl)?;
    if !doc.root_element().has_tag_name("DIDL-Lite") {
        return Err("The media server did not return a media listing.".into());
    }
    let items = doc
        .root_element()
        .children()
        .take(1500)
        .filter_map(|node| {
            let title = display_title(child(node, "title")?);
            let target = if node.has_tag_name("container") {
                let id = node.attribute("id").filter(|id| id.len() <= 1024)?;
                Target::Folder(service.clone(), id.to_owned())
            } else if node.has_tag_name("item") {
                let resource = node
                    .children()
                    .filter(|resource| resource.has_tag_name("res"))
                    .find_map(|resource| {
                        let mime = resource.attribute("protocolInfo")?.split(':').nth(2)?;
                        if !mime.starts_with("video/")
                            && !mime.starts_with("audio/")
                            && !mime.starts_with("image/")
                            && !matches!(mime, "application/ogg" | "application/octet-stream" | "*")
                        {
                            return None;
                        }
                        let url = service.control.join(resource.text()?.trim()).ok()?;
                        service
                            .control
                            .host()
                            .filter(|host| same_device(&url, host.clone()))?;
                        Some(url)
                    })?;
                Target::Media(resource)
            } else {
                return None;
            };
            Some(Item { title, target })
        })
        .collect();
    Ok(items)
}

#[cfg(test)]
#[test]
fn discovery_and_browsing_stay_on_the_responding_device() {
    let address = "192.168.1.2".parse().unwrap();
    let reply = |url| format!("HTTP/1.1 200 OK\r\nST: {MEDIA_SERVER}\r\nLocation: {url}\r\n\r\n");
    let location =
        response_location(reply("http://192.168.1.2/device.xml").as_bytes(), address).unwrap();
    assert!(
        response_location(reply("http://192.168.1.3/device.xml").as_bytes(), address).is_none()
    );
    let xml = format!(
        "<root><device><friendlyName> Test server </friendlyName><serviceList><service><serviceType>{CONTENT_DIRECTORY}1</serviceType><controlURL>/browse</controlURL></service></serviceList></device></root>"
    );
    let (service, title) = service(&location, &xml).unwrap();
    assert_eq!(title.as_deref(), Some("Test server"));
    let items = entries(&service, r#"<DIDL-Lite xmlns:dc="http://purl.org/dc/elements/1.1/">
      <container id="a&amp;b"><dc:title>Videos</dc:title></container>
      <item><dc:title>On server</dc:title><res protocolInfo="http-get:*:video/mp4:*">/clip.mp4</res></item>
      <item><dc:title>Off server</dc:title><res protocolInfo="http-get:*:video/mp4:*">http://192.168.1.9/wrong.mp4</res></item>
      </DIDL-Lite>"#).unwrap();
    assert_eq!(items.len(), 2);
    assert!(matches!(&items[0].target, Target::Folder(_, id) if id == "a&b"));
    assert!(matches!(&items[1].target, Target::Media(url) if url.path() == "/clip.mp4"));
}
