// @author kongweiguang

//! 密钥环、密钥状态与宿主状态：轮换、撤销、回退、同序冲突与幂等。

mod support;

use runba_market_signature::{
    CatalogState, ErrorCode, KeyEntry, KeyRing, KeyStatus, MAX_SEQUENCE, accept_catalog_snapshot,
    verify_catalog_signature,
};
use support::{accept, assert_code, catalog_bytes, key_a, key_b, vectors};

fn ring(entries: Vec<KeyEntry>) -> KeyRing {
    KeyRing::new(entries).expect("测试密钥环配置必须合法")
}

fn ring_a() -> KeyRing {
    ring(vec![KeyEntry::active(vectors::KEY_A_PUBLIC).expect("A")])
}

fn ring_b() -> KeyRing {
    ring(vec![KeyEntry::active(vectors::KEY_B_PUBLIC).expect("B")])
}

#[test]
fn first_use_accepts_and_returns_next_state() {
    let accepted = accept(&vectors::A7, &ring_a(), None).expect("首次使用应接受");
    assert!(!accepted.idempotent);
    assert_eq!(accepted.snapshot.sequence(), 7);
    assert_eq!(accepted.next_state.last_sequence(), 7);
    assert_eq!(
        accepted.next_state.last_digest_hex(),
        vectors::DOCUMENTED_DIGEST_HEX
    );
    // 用返回状态重放同一份快照属于重试，不是新目录。
    let retried =
        accept(&vectors::A7, &ring_a(), Some(&accepted.next_state)).expect("同序同字节应幂等");
    assert!(retried.idempotent);
    assert_eq!(retried.next_state, accepted.next_state);
}

#[test]
fn same_sequence_with_different_bytes_conflicts() {
    let state = CatalogState::from_hex(20, vectors::B20.digest_hex).expect("B20 状态必须合法");
    assert_code(
        accept(&vectors::B20_ALT, &ring_b(), Some(&state)),
        ErrorCode::SequenceConflict,
    );
    // 同序同字节仍然接受，冲突判断依据是字节摘要而不是“内容看起来一样”。
    let accepted = accept(&vectors::B20, &ring_b(), Some(&state)).expect("幂等重试");
    assert!(accepted.idempotent);
}

#[test]
fn lower_sequence_is_a_rollback() {
    let state = CatalogState::from_hex(8, vectors::A8_LF.digest_hex).expect("A8 状态");
    assert_code(
        accept(&vectors::A7, &ring_a(), Some(&state)),
        ErrorCode::SequenceRollback,
    );
}

#[test]
fn higher_sequence_advances_state() {
    let state = CatalogState::from_hex(3, vectors::B3.digest_hex).expect("B3 状态");
    let accepted = accept(&vectors::B20, &ring_b(), Some(&state)).expect("序号前进");
    assert!(!accepted.idempotent);
    assert_eq!(accepted.next_state.last_sequence(), 20);
    assert_eq!(
        accepted.next_state.last_digest_hex(),
        vectors::B20.digest_hex
    );
    assert_eq!(accepted.snapshot.key_id_hex(), vectors::B20.key_id_hex);
}

#[test]
fn unknown_key_is_rejected() {
    assert_code(
        accept(&vectors::B20, &ring_a(), None),
        ErrorCode::UnknownKey,
    );
    assert_code(ring_a().find(&key_b().key_id()), ErrorCode::UnknownKey);
}

#[test]
fn revoked_key_rejects_even_a_valid_signature() {
    let ring = ring(vec![
        KeyEntry::revoked(vectors::KEY_C_PUBLIC).expect("C 撤销条目"),
    ]);
    // C40 的签名本身有效：先用单键路径证明这一点，再证明撤销优先。
    assert!(
        verify_catalog_signature(
            &catalog_bytes(&vectors::C40),
            vectors::C40.signature,
            &support::key_c()
        )
        .is_ok()
    );
    assert_code(accept(&vectors::C40, &ring, None), ErrorCode::RevokedKey);
}

#[test]
fn retired_key_accepts_history_up_to_its_bound() {
    let ring = ring(vec![
        KeyEntry::retired(vectors::KEY_A_PUBLIC, 8).expect("A 已轮换"),
        KeyEntry::active(vectors::KEY_B_PUBLIC).expect("B 新键"),
    ]);
    let accepted = accept(&vectors::A8_LF, &ring, None).expect("上界内的历史快照");
    assert_eq!(accepted.snapshot.sequence(), 8);
    assert_code(
        accept(&vectors::A9_CRLF, &ring, None),
        ErrorCode::RetiredKey,
    );
    // 轮换后由新键推进状态，旧键的上界不影响新序号。
    let rotated = accept(&vectors::B20, &ring, Some(&accepted.next_state)).expect("新键推进");
    assert!(!rotated.idempotent);
    assert_eq!(rotated.next_state.last_sequence(), 20);
}

#[test]
fn checks_run_in_the_contract_order() {
    let revoked_a = ring(vec![
        KeyEntry::revoked(vectors::KEY_A_PUBLIC).expect("A 撤销"),
    ]);
    // 签名先于密钥状态：篡改字节先得到 INVALID_SIGNATURE，而不是 REVOKED_KEY。
    let mut tampered = catalog_bytes(&vectors::A8_LF);
    tampered[0] ^= 0x01;
    assert_code(
        accept_catalog_snapshot(runba_market_signature::AcceptRequest {
            catalog_bytes: &tampered,
            signature_text: vectors::A8_LF.signature,
            key_ring: &revoked_a,
            state: None,
        }),
        ErrorCode::InvalidSignature,
    );
    // 密钥状态先于状态单调性：撤销键遇到更旧的已保存序号时先报 REVOKED_KEY。
    let revoked_c = ring(vec![
        KeyEntry::revoked(vectors::KEY_C_PUBLIC).expect("C 撤销"),
    ]);
    let active_c = ring(vec![
        KeyEntry::active(vectors::KEY_C_PUBLIC).expect("C active"),
    ]);
    let newer_state = CatalogState::from_hex(100, &"00".repeat(32)).expect("人为的更新状态");
    assert_code(
        accept(&vectors::C40, &revoked_c, Some(&newer_state)),
        ErrorCode::RevokedKey,
    );
    // 同样的序号在 active 键下才会进入回退判断。
    assert_code(
        accept(&vectors::C40, &active_c, Some(&newer_state)),
        ErrorCode::SequenceRollback,
    );
}

#[test]
fn corrupted_state_is_rejected() {
    let digest = vectors::DOCUMENTED_DIGEST_HEX;
    assert!(CatalogState::from_hex(7, digest).is_ok());
    for bad_digest in [
        digest.to_uppercase(),
        digest[..63].to_owned(),
        format!("{digest}0"),
        "z".repeat(64),
        String::new(),
    ] {
        assert_code(
            CatalogState::from_hex(7, &bad_digest),
            ErrorCode::InvalidState,
        );
    }
    for bad_sequence in [0, MAX_SEQUENCE + 1] {
        assert_code(
            CatalogState::from_hex(bad_sequence, digest),
            ErrorCode::InvalidState,
        );
    }
    let state = CatalogState::from_hex(7, digest).expect("合法状态");
    assert_eq!(state.last_sequence(), 7);
    assert_eq!(state.last_digest_hex(), digest);
}

#[test]
fn keyring_configuration_errors_are_reported_as_invalid_keyring() {
    assert_code(KeyRing::new(Vec::new()), ErrorCode::InvalidKeyring);

    let entry = KeyEntry::active(vectors::KEY_A_PUBLIC).expect("A active");
    assert_code(
        KeyRing::new(vec![entry.clone(), entry]),
        ErrorCode::InvalidKeyring,
    );
    assert_code(
        KeyEntry::new(key_a(), KeyStatus::Retired, None),
        ErrorCode::InvalidKeyring,
    );
    assert_code(
        KeyEntry::new(key_a(), KeyStatus::Active, Some(8)),
        ErrorCode::InvalidKeyring,
    );
    assert_code(
        KeyEntry::new(key_a(), KeyStatus::Revoked, Some(8)),
        ErrorCode::InvalidKeyring,
    );
    assert_code(
        KeyEntry::retired(vectors::KEY_A_PUBLIC, 0),
        ErrorCode::InvalidKeyring,
    );
    assert_code(
        KeyEntry::retired(vectors::KEY_A_PUBLIC, MAX_SEQUENCE + 1),
        ErrorCode::InvalidKeyring,
    );
    // 公钥文本本身坏了，报的是公钥错误而不是密钥环错误。
    assert_code(
        KeyEntry::active("not a public key"),
        ErrorCode::InvalidPublicKey,
    );

    let retired = KeyEntry::retired(vectors::KEY_A_PUBLIC, 8).expect("A retired");
    assert_eq!(retired.status(), KeyStatus::Retired);
    assert_eq!(retired.accepted_up_to(), Some(8));
    assert_eq!(retired.key_id_hex(), vectors::DOCUMENTED_KEY_ID_HEX);
    assert!(retired.assert_usable(8).is_ok());
    assert_code(retired.assert_usable(9), ErrorCode::RetiredKey);

    let active = KeyEntry::active(vectors::KEY_A_PUBLIC).expect("A active");
    assert_eq!(active.accepted_up_to(), None);
    assert!(active.assert_usable(MAX_SEQUENCE).is_ok());

    let revoked = KeyEntry::revoked(vectors::KEY_C_PUBLIC).expect("C revoked");
    assert_eq!(revoked.status(), KeyStatus::Revoked);
    assert_code(revoked.assert_usable(1), ErrorCode::RevokedKey);
}

#[test]
fn key_id_lookup_uses_derived_ids_only() {
    let ring = ring(vec![KeyEntry::active(vectors::KEY_A_PUBLIC).expect("A")]);
    let entry = ring.find(&key_a().key_id()).expect("A 在环内");
    assert_eq!(entry.key_id_hex(), vectors::DOCUMENTED_KEY_ID_HEX);
    assert_eq!(ring.entries().len(), 1);
}
