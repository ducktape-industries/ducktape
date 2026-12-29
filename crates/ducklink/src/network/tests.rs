use super::*;

const GENESIS: [u8; DIGEST] = [0x65; DIGEST];

fn link(lets: Lets, introducers: Vec<Coordinator>) -> NetworkLink {
    NetworkLink {
        network: ChainId::of("tls", &GENESIS).unwrap(),
        brings: Some(Brings {
            lets,
            genesis: GENESIS,
            set: [7; 16],
            introducers,
            computers: Vec::new(),
        }),
    }
}

#[test]
fn a_member_opens_a_network_by_its_name_and_eight_digits_as_a_person_types_them() {
    let network = ChainId::of("tls", &GENESIS).unwrap();
    let bare = NetworkLink {
        network,
        brings: None,
    };
    assert_eq!(bare.to_string(), "duck://tls-65656565");
    for typed in [
        "duck://tls-65656565",
        " DUCK://TLS-65656565\n",
        "duck://tls-65656565/",
    ] {
        assert_eq!(NetworkLink::read(typed), Ok(bare.clone()), "{typed}");
    }
}

#[test]
fn an_invitation_and_the_code_to_add_a_device_by_read_back_whatever_their_case() {
    let ours = Coordinator {
        key: vec![9; 32],
        at: "introducer.example:9100".into(),
    };
    let mut to_its_computer = link(Lets::Invited([3; 32]), Vec::new());
    let brings = to_its_computer.brings.as_mut().unwrap();
    brings.computers = vec![Computer {
        key: vec![8; 32],
        at: vec!["192.168.0.7:9100".into(), "100.64.0.7:9100".into()],
    }];
    for link in [
        link(Lets::Invited([3; 32]), Vec::new()),
        link(Lets::Invited([3; 32]), vec![ours]),
        link(Lets::OwnDevice, Vec::new()),
        to_its_computer,
    ] {
        let text = link.to_string();
        assert_eq!(NetworkLink::read(&text), Ok(link.clone()));
        assert_eq!(
            NetworkLink::read(&text.to_ascii_lowercase()),
            Ok(link.clone())
        );
        assert_eq!(NetworkLink::read(&text.to_ascii_uppercase()), Ok(link));
    }
    let invitation = link(Lets::Invited([3; 32]), Vec::new()).to_string();
    let (named, letters) = invitation.split_once('#').unwrap();
    assert_eq!((named, letters.len()), ("duck://tls-65656565", 143));
}

#[test]
fn a_link_from_before_links_named_computers_reads_with_none() {
    let known = link(Lets::OwnDevice, Vec::new());
    let letters = known.brings.as_ref().unwrap().letters();
    let mut written = letters::read(&letters).unwrap();
    written.truncate(written.len() - size_of::<u32>());
    let before = format!("duck://tls-65656565#{}", letters::write(&written));
    assert_eq!(NetworkLink::read(&before), Ok(known));
}

#[test]
fn a_link_of_a_later_build_reads_without_the_field_it_gained_and_asks_for_an_update_for_a_word() {
    let known = link(Lets::OwnDevice, Vec::new());
    let brings = known.brings.as_ref().unwrap();
    let mut written = letters::read(&brings.letters()).unwrap();
    written.extend([1, 2, 3]);
    let grown = format!("duck://tls-65656565#{}", letters::write(&written));
    assert_eq!(NetworkLink::read(&grown), Ok(known));
    let later = Written {
        lets: Open::carried(vec![250, 1]),
        genesis_past_the_salt: [0; DIGEST - SALT],
        set: [0; 16],
        introducers: Vec::new(),
        computers: Later::default(),
    };
    let later = letters::write(&abi::encode(&later));
    let refused = NetworkLink::read(&format!("duck://tls-65656565#{later}")).unwrap_err();
    assert_eq!(refused.reason, UNSUPPORTED);
}

#[test]
fn a_text_after_the_scheme_that_names_a_network_is_meant_as_its_link() {
    for typed in [
        " DUCK://TLS-65656565\n",
        "duck://tls",
        "duck://tls-65656565#cut",
    ] {
        let meant = NetworkLink::meant(typed).unwrap();
        assert_eq!(meant, NetworkLink::read(typed), "{typed}");
    }
    for other in [
        "",
        "duck:",
        "https://tls.example",
        "duck://#LETTERS",
        "🦆🦆",
    ] {
        assert_eq!(NetworkLink::meant(other), None, "{other}");
    }
}

#[test]
fn a_link_that_was_cut_or_is_no_networks_is_refused() {
    let whole = link(Lets::Invited([3; 32]), Vec::new()).to_string();
    let (_, letters) = whole.split_once('#').unwrap();
    for text in [
        "",
        "tls-65656565",
        "https://tls-65656565",
        "duck://tls",
        "duck://tls-65656565/chat/general",
        "duck://tls-65656565#",
        "duck://tls-65656565#add",
        &whole[..whole.len() - 20],
        &format!("duck://#{letters}"),
    ] {
        let refused = NetworkLink::read(text).expect_err(text);
        assert_eq!(refused.reason, INVALID_INPUT, "{text}");
    }
}
