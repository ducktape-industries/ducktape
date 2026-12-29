use commonware_codec::Encode as _;
use commonware_cryptography::Signer as _;
use commonware_cryptography::ed25519::PrivateKey;

use super::*;
use crate::SetupCode;

fn access(node: &PrivateKey, sequence: u64) -> Access {
    Access {
        node: node.public_key().as_ref().try_into().unwrap(),
        chain: "home".into(),
        coordinators: vec![Coordinator {
            key: [7; 32],
            at: "coordinator.example:9100".into(),
        }],
        sequence,
    }
}

#[test]
fn access_info_reads_back_as_written_only_while_the_nodes_signature_holds() {
    let node = PrivateKey::from_seed(1);
    let pass = Pass {
        signed: access(&node, 3).sign(&node),
        invite: None,
    };
    let written = pass.write();
    assert!(written.starts_with("ducktape-access:"));
    assert_eq!(Pass::read(&written), Ok(pass.clone()));
    assert_eq!(
        Pass::read(&written.to_ascii_uppercase()),
        Err(Unread::Prefix)
    );
    let mut forged = pass.clone();
    forged.signed.access.sequence = 4;
    assert_eq!(Pass::read(&forged.write()), Err(Unread::Signature));
    let mut other = pass;
    other.signed = access(&node, 3).sign(&PrivateKey::from_seed(2));
    assert_eq!(Pass::read(&other.write()), Err(Unread::Signature));
}

#[test]
fn a_link_is_the_letters_alone_in_capitals_and_reads_back_from_where_it_was_pasted() {
    let node = PrivateKey::from_seed(1);
    let pass = Pass::inviting(access(&node, 3).sign(&node));
    let link = pass.linked();
    let held = link.strip_prefix("duck://#").unwrap();
    let is_letter = |c: char| c.is_ascii_uppercase() || ('2'..='7').contains(&c);
    assert!(held.chars().all(is_letter), "{held}");
    for text in [
        link.clone(),
        format!(" {link}\n"),
        format!("Join us: {link}"),
        link.to_ascii_lowercase(),
    ] {
        assert_eq!(Pass::read(&text), Ok(pass.clone()), "{text}");
    }
    for cut in ["duck://#", &link[..link.len() - 40]] {
        assert_eq!(Pass::read(cut), Err(Unread::Shape), "{cut}");
    }
    for text in ["duck://", "duck://home-725bcad1/chat/general#7", held] {
        assert_eq!(Pass::read(text), Err(Unread::Prefix), "{text}");
    }
}

#[test]
fn an_invite_an_earlier_app_made_still_opens() {
    let node = PrivateKey::from_seed(1);
    let page = "https://example.org/link/";
    let pass = Pass::inviting(access(&node, 3).sign(&node));
    let written = pass.write();
    let letters = written.replace("ducktape-access:", "");
    let capitals = written.to_ascii_uppercase();
    for text in [
        written.clone(),
        format!("🦆{letters}"),
        format!("  🦆 {letters}\n"),
        format!("🦆{written}"),
        format!("{page}#{capitals}"),
        format!("duck://#{capitals}"),
        format!("{page}#{written}"),
        format!("{page}#🦆{letters}"),
    ] {
        assert_eq!(Pass::read(&text), Ok(pass.clone()), "{text}");
    }
    assert_eq!(Pass::read("🦆https://a.example.org"), Err(Unread::Letters));
    let home = format!("{page}#home");
    let unnamed = format!("{page}#{letters}");
    for text in [page, &home, &unnamed, "http://10.0.0.2:26600/#"] {
        assert_eq!(Pass::read(text), Err(Unread::Prefix), "{text}");
    }
}

#[test]
fn a_node_writes_the_access_info_every_installed_app_reads() {
    let node = PrivateKey::from_seed(1);
    let access = access(&node, 3);
    let signature = node.sign(ACCESS, &borsh::to_vec(&access).unwrap());
    let bytes = borsh::to_vec(&(&access, signature.as_ref().to_vec(), None::<[u8; 32]>)).unwrap();
    let text = format!(
        "ducktape-access:{}",
        letters::write(&bytes).to_ascii_lowercase()
    );
    let pass = Pass {
        signed: access.sign(&node),
        invite: None,
    };
    assert_eq!(pass.write(), text);
    assert_eq!(Pass::read(&text), Ok(pass.clone()));
    let invited = Pass::inviting(pass.signed);
    assert_eq!(Pass::read(&invited.write()), Ok(invited));
}

#[test]
fn access_info_a_later_build_grew_is_read_for_what_this_build_knows_and_kept_whole() {
    let node = PrivateKey::from_seed(1);
    let access = access(&node, 3);
    let frame = |bytes: Vec<u8>| borsh::to_vec(&bytes).unwrap();
    let framed = |bytes: Vec<Vec<u8>>| {
        let count = u32::try_from(bytes.len()).unwrap().to_le_bytes().to_vec();
        [vec![count], bytes.into_iter().map(frame).collect()]
            .concat()
            .concat()
    };
    let wss = [vec![9u8], frame(b"wss://coordinator.example".to_vec())].concat();
    let udp = [vec![0u8], frame(b"coordinator.example:9100".to_vec())].concat();
    let both = [vec![7; 32], framed(vec![wss.clone(), udp]), vec![1, 1]].concat();
    let later_alone = [vec![8; 32], framed(vec![wss])].concat();
    let told = [
        access.node.to_vec(),
        frame(b"home".to_vec()),
        framed(vec![both, later_alone]),
        3u64.to_le_bytes().to_vec(),
        frame(b"a later field".to_vec()),
    ]
    .concat();
    let signature = node.sign(ACCESS, &told).as_ref().to_vec();
    let text = [frame(told), frame(signature), vec![0], vec![5; 9]].concat();
    let text = format!(
        "ducktape-home:{}",
        letters::write(&text).to_ascii_lowercase()
    );
    let pass = Pass::read(&text).unwrap();
    assert_eq!(pass.signed.access, access);
    let invited = Pass::inviting(pass.signed);
    assert_eq!(Pass::read(&invited.write()), Ok(invited.clone()));
    let link = invited.linked();
    assert!(!link.to_ascii_lowercase().contains("ducktape"), "{link}");
    assert_eq!(Pass::read(&link), Ok(invited));
}

#[test]
fn an_invite_proves_only_the_device_and_node_it_was_signed_for() {
    let node = PrivateKey::from_seed(1);
    let secret = PrivateKey::from_seed(5);
    let pass = Pass {
        signed: access(&node, 1).sign(&node),
        invite: Some(secret.encode().as_ref().try_into().unwrap()),
    };
    let read = Pass::read(&pass.write()).unwrap();
    let node_key = read.signed.access.node;
    let device = [9u8; 32];
    let proof = Proof::read(&read.invited(&device).unwrap().write()).unwrap();
    let invite: [u8; 32] = secret.public_key().as_ref().try_into().unwrap();
    assert_eq!(proof.invite(&node_key, &device), Some(invite));
    assert_eq!(proof.invite(&node_key, &[8u8; 32]), None);
    assert_eq!(proof.invite(&[0u8; 32], &device), None);
    let code = SetupCode::mint();
    assert!(!code.proves(&proof, &node_key, &device));
    assert_eq!(read.invite_key(), Some(invite));
    let uninvited = Pass {
        invite: None,
        ..read
    };
    assert_eq!(uninvited.invite_key(), None);
    let fresh = Pass::inviting(uninvited.signed.clone());
    let again = Pass::inviting(uninvited.signed);
    assert_ne!(fresh.invite_key(), again.invite_key());
    let proof = fresh.invited(&device).unwrap();
    assert_eq!(proof.invite(&node_key, &device), fresh.invite_key());
}

#[test]
fn a_setup_proof_holds_for_its_own_code_node_and_device_alone() {
    let code = SetupCode::mint();
    let (node, device) = ([1u8; 32], [2u8; 32]);
    let proof = Proof::read(&code.prove(&node, &device).write()).unwrap();
    assert!(code.proves(&proof, &node, &device));
    assert!(!code.proves(&proof, &node, &[3u8; 32]));
    assert!(!code.proves(&proof, &[3u8; 32], &device));
    assert!(!SetupCode::mint().proves(&proof, &node, &device));
    assert_eq!(proof.invite(&node, &device), None);
}

#[test]
fn an_invite_signs_what_its_key_verifies_and_a_pass_without_one_signs_nothing() {
    use commonware_codec::{Copying, DecodeExt as _};
    use commonware_cryptography::Verifier as _;
    use commonware_cryptography::ed25519::{PublicKey, Signature};

    let node = PrivateKey::from_seed(1);
    let signed = access(&node, 1).sign(&node);
    let pass = Pass::inviting(signed.clone());
    let signature = pass.invite_signs(b"use", b"this key").unwrap();
    let key = PublicKey::decode(Copying(pass.invite_key().unwrap().as_slice())).unwrap();
    let signature = Signature::decode(Copying(signature.as_slice())).unwrap();
    assert!(key.verify(b"use", b"this key", &signature));
    assert!(!key.verify(b"use", b"that key", &signature));
    assert!(!key.verify(b"other", b"this key", &signature));
    let uninvited = Pass {
        signed,
        invite: None,
    };
    assert_eq!(uninvited.invite_signs(b"use", b"this key"), None);
}

// The line the identity program makes, as its own test in programs (identity's `line/tests.rs`) holds it.
const BY_NO_NODE: &str = concat!(
    "duck://#TMAAAAABAEAQCAIBAEAQCAIBAEAQCAIBAEAQCAIBAEAQCAIBAEAQCAIBAECAAAAA",
    "OBXW4ZABAAAAAPYAAAAAGAYDAMBQGAYDAMBQGAYDAMBQGAYDAMBQGAYDAMBQGAYDAMBQGAYB",
    "AAAAAFYAAAAAAEQAAAAHEZLMMF4S4ZLYMFWXA3DFHI4TCMBQA4AAAAAAAAAAAAIAAAAAEAQC",
    "AIBAEAQCAIBAEAQCAIBAEAQCAIBAEAQCAIBAEAQCAIBAEAQAAAAAAAIJBEEQSCIJBEEQSCIJ",
    "BEEQSCIJBEEQSCIJBEEQSCIJBEEQSCIJBE",
);

#[test]
fn a_text_no_node_signed_leads_through_each_member_it_names_and_opens_no_app() {
    let passes = Pass::handed(BY_NO_NODE).unwrap();
    let through: Vec<[u8; 32]> = (passes.iter())
        .map(|pass| pass.signed.access.node)
        .collect();
    assert_eq!(through, [[1; 32], [2; 32]]);
    let secret = PrivateKey::decode(Copying([9; 32].as_slice())).unwrap();
    for pass in &passes {
        let access = &pass.signed.access;
        assert_eq!((access.chain.as_str(), access.sequence), ("pond", 7));
        let relay = Coordinator {
            key: [3; 32],
            at: "relay.example:9100".into(),
        };
        assert_eq!(access.coordinators, [relay]);
        let device = [5; 32];
        let proof = pass.invited(&device).unwrap();
        assert_eq!(
            proof.invite(&access.node, &device).as_ref(),
            secret.public_key().as_ref().first_chunk()
        );
    }
    assert_eq!(Pass::read(BY_NO_NODE), Err(Unread::Unsigned));
}

#[test]
fn a_text_a_node_signed_is_handed_over_as_the_one_pass_it_is_only_while_it_holds() {
    let node = PrivateKey::from_seed(1);
    let pass = Pass::inviting(access(&node, 3).sign(&node));
    assert_eq!(Pass::handed(&pass.linked()), Ok(vec![pass.clone()]));
    for signature in [vec![0; 64], Vec::new()] {
        let mut forged = pass.clone();
        forged.signed.signature = signature;
        assert_eq!(Pass::handed(&forged.linked()), Err(Unread::Signature));
    }
}
