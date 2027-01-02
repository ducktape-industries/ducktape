//! What `ducktape run` tells the person setting up a workspace on this computer.

use std::io::IsTerminal as _;
use std::net::SocketAddr;
use std::path::Path;

use super::Ink;

#[derive(Clone, Copy)]
pub(super) enum Words {
    English,
    Korean,
}

impl Words {
    pub(super) fn for_stdout() -> Self {
        Self::for_output(std::io::stdout().is_terminal(), |name| {
            std::env::var(name).ok()
        })
    }

    fn for_output(terminal: bool, get: impl Fn(&str) -> Option<String>) -> Self {
        if !terminal {
            return Self::English;
        }
        let locale = ["LC_ALL", "LC_MESSAGES", "LANG"]
            .into_iter()
            .filter_map(get)
            .find(|value| !value.is_empty())
            .unwrap_or_default();
        let tag = locale.split(['.', '@']).next().unwrap_or_default();
        match abi::locale::pick(&[tag.to_owned()], "en", &["ko"]) {
            "ko" => Self::Korean,
            _ => Self::English,
        }
    }

    /// What to enter on the person's own computer: the code alone where an app finds this computer by it, else the
    /// link, which leads here only from where `at` does.
    pub(super) fn waiting(self, ink: &Ink, at: SocketAddr, code: &str, by_code: bool) -> String {
        let here_alone = at.ip().is_loopback();
        let (title, enter, meets, keep) = match self {
            Self::English => (
                "ducktape · ready to create a workspace on this computer",
                "In the Ducktape app on your own computer, choose\n  Start a workspace → Another computer, and enter this setup code:",
                "The two can be on different networks. A coordinator tells each where\n  the other is. It sees both addresses, never the code.",
                "Keep the code private: it is a password until the workspace is created.\n  Leave this running. Starting it again shows the same code.",
            ),
            Self::Korean => (
                "ducktape · 이 컴퓨터에서 워크스페이스를 만들 준비가 되었습니다",
                "내 컴퓨터의 Ducktape 앱에서\n  워크스페이스 만들기 → 다른 컴퓨터를 선택하고 이 설정 코드를 입력하세요:",
                "두 컴퓨터가 서로 다른 네트워크에 있어도 됩니다. 코디네이터가 서로의 위치를\n  알려 줍니다. 두 컴퓨터의 주소는 보지만 코드는 보지 못합니다.",
                "코드는 워크스페이스를 만들 때까지 비밀번호와 같습니다. 다른 사람에게 보여 주지 마세요.\n  계속 켜 두세요. 다시 시작해도 코드는 그대로입니다.",
            ),
        };
        let open = match (self, by_code, here_alone) {
            (Self::English, true, true) => "Or open this in a browser on this computer:",
            (Self::English, true, false) => {
                "Or open this link in a browser, or enter it in place of the code:"
            }
            (Self::English, false, true) => "Open this in a browser on this computer:",
            (Self::English, false, false) => {
                "In the Ducktape app on your own computer, choose\n  Start a workspace → Another computer, and enter this link, or open it in a browser:"
            }
            (Self::Korean, true, true) => "또는 이 컴퓨터의 브라우저에서 이 링크를 여세요:",
            (Self::Korean, true, false) => {
                "또는 이 링크를 브라우저에서 열거나 코드 대신 입력하세요:"
            }
            (Self::Korean, false, true) => "이 컴퓨터의 브라우저에서 이 링크를 여세요:",
            (Self::Korean, false, false) => {
                "내 컴퓨터의 Ducktape 앱에서\n  워크스페이스 만들기 → 다른 컴퓨터를 선택하고 이 링크를 입력하거나, 브라우저에서 여세요:"
            }
        };
        let to_enter = match by_code {
            true => format!("  {enter}\n\n    {}\n\n  {meets}\n\n", ink.bold(code)),
            false => String::new(),
        };
        format!(
            "\n  {}\n\n{to_enter}  {open}\n    {}\n\n  {}\n\n",
            ink.bold(title),
            ink.bold(&format!("http://{at}/#setup={code}")),
            ink.dim(keep),
        )
    }

    pub(super) fn press_allow(self) -> String {
        let said = match self {
            Self::English => halo_node::process::press_allow("ducktape"),
            Self::Korean => {
                "macOS가 “ducktape”에 들어오는 네트워크 연결을 허용할지 물으면 허용을 누르세요."
                    .to_owned()
            }
        };
        format!("  {said}\n\n")
    }

    pub(super) fn ready(self, ink: &Ink, set_up: &noded::SetUp, key: &Path) -> String {
        let noded::SetUp::Founded { network, halo } = set_up;
        let (said, reached, title, why) = match self {
            Self::English => (
                format!("Your workspace {network} runs on this computer."),
                match halo {
                    Some(at) => format!("Members reach it at {at}"),
                    None => "No direct address is published for this computer.".to_owned(),
                },
                "Keep this computer’s key safe:",
                "Without this key, the workspace cannot save any more changes.\n    While this is the only computer, losing it means losing the workspace too.\n    The key alone cannot restore it. Once a second computer joins, back up the key\n    somewhere private. Anyone with a copy can make decisions for the workspace.",
            ),
            Self::Korean => (
                format!("이 컴퓨터에서 {network} 워크스페이스를 실행합니다."),
                match halo {
                    Some(at) => format!("멤버가 접속할 주소: {at}"),
                    None => "이 컴퓨터에 직접 접속할 주소는 공개하지 않았습니다.".to_owned(),
                },
                "이 컴퓨터의 키를 안전하게 보관하세요:",
                "이 키를 잃으면 워크스페이스에 더는 변경 사항을 저장할 수 없습니다.\n    컴퓨터가 이 한 대뿐일 때는 이 컴퓨터를 잃으면 워크스페이스도 잃습니다.\n    키만으로는 복구할 수 없습니다. 두 번째 컴퓨터를 연결한 뒤에 키를 따로 보관하세요.\n    복사본이 있는 사람은 워크스페이스의 운영을 결정할 수 있으니 비공개로 보관하세요.",
            ),
        };
        format!(
            "  {} {}\n    {}\n\n  {}\n    {}\n    {why}\n\n",
            ink.done("✓"),
            ink.bold(&said),
            ink.dim(&reached),
            ink.bold(title),
            key.display(),
        )
    }
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};

    use super::{Ink, Words};

    const HERE: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 9100);
    const ELSEWHERE: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 9)), 9100);

    #[test]
    fn setup_names_the_desktop_choices_and_explains_what_the_key_cannot_restore() {
        let ink = Ink { styled: false };
        let setup = noded::SetUp::Founded {
            network: "pond".into(),
            halo: None,
        };
        let key = noded::Workspace::at("/srv/pond").identity_path();
        let locale = |name: &str| {
            Some(
                match name {
                    "LC_ALL" => "",
                    "LC_MESSAGES" => "ko_KR.UTF-8",
                    _ => "en",
                }
                .to_owned(),
            )
        };
        for (words, path, private, lost, warning, power) in [
            (
                Words::for_output(false, locale),
                "Start a workspace → Another computer",
                "Keep the code private",
                "cannot save any more changes",
                "key alone cannot restore",
                "Anyone with a copy",
            ),
            (
                Words::for_output(true, locale),
                "워크스페이스 만들기 → 다른 컴퓨터",
                "다른 사람에게 보여 주지 마세요",
                "더는 변경 사항을 저장할 수 없습니다",
                "키만으로는 복구할 수 없습니다",
                "복사본이 있는 사람",
            ),
        ] {
            for (by_code, at) in [(true, HERE), (true, ELSEWHERE), (false, ELSEWHERE)] {
                let waiting = words.waiting(&ink, at, "abcd", by_code);
                let link = format!("http://{at}/#setup=abcd");
                for text in [path, private, &link] {
                    assert!(waiting.contains(text), "{waiting}");
                }
                assert_eq!(waiting.contains("\n\n    abcd\n\n"), by_code, "{waiting}");
            }
            let said = words.ready(&ink, &setup, &key);
            for text in ["pond", "/srv/pond/identity.key", lost, warning, power] {
                assert!(said.contains(text), "{said}");
            }
        }
    }

    #[test]
    fn a_person_at_a_mac_is_told_the_button_its_firewall_shows_them() {
        for (words, button) in [
            (Words::English, "press Allow"),
            (Words::Korean, "허용을 누르세요"),
        ] {
            let said = words.press_allow();
            assert!(said.contains("ducktape") && said.contains(button), "{said}");
        }
    }
}
