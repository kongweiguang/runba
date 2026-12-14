// @author kongweiguang
// 由 tests/fixtures/generate.mjs 从 runba-market/scripts/signature.mjs 生成，勿手改。
// 输入为 P03m 签名字节实现与签名契约文档的公开向量；种子全部是公开测试材料，禁止用于发布。
// 只签规范序号：每条向量的目录 sequence 都是十进制正整数字面量，且与 trusted comment 一致。
// 本文件同时被多个测试目标编译，未用到的向量是预期情况。
#![allow(dead_code)]

/// 一组“目录原始字节 + 签名文件文本”的测试向量。
pub struct Vector {
    /// `catalog.json` 原始字节的十六进制。
    pub catalog_hex: &'static str,
    /// `catalog.json.minisig` 全文。
    pub signature: &'static str,
    /// 目录 SHA-256 小写十六进制。
    pub digest_hex: &'static str,
    /// trusted comment 中声明的序号。
    pub sequence: u64,
    /// 签发者 key id，展示序。
    pub key_id_hex: &'static str,
}

/// 公钥 A（文档公开向量的种子），轮换前的主键。
pub const KEY_A_PUBLIC: &str = "untrusted comment: Runba market key 4C476354A75A4756\nRWRWR1qnVGNHTAOhB7/zzhC+HXDdGOdLwJln5NYwm6UNXx3chmQSVTG4\n";

/// 公钥 A 的单行裸 Base64 形式。
pub const KEY_A_PUBLIC_BARE: &str = "RWRWR1qnVGNHTAOhB7/zzhC+HXDdGOdLwJln5NYwm6UNXx3chmQSVTG4";

/// 公钥 A，算法标签被改成预哈希的 `ED`。
pub const KEY_A_PUBLIC_ED_TAG: &str = "untrusted comment: Runba market key 4C476354A75A4756\nRURWR1qnVGNHTAOhB7/zzhC+HXDdGOdLwJln5NYwm6UNXx3chmQSVTG4\n";

/// 公钥 A，块内 key id 被改坏，与派生值不符。
pub const KEY_A_PUBLIC_BAD_KEY_ID: &str = "untrusted comment: Runba market key 4C476354A75A4756\nRWSpR1qnVGNHTAOhB7/zzhC+HXDdGOdLwJln5NYwm6UNXx3chmQSVTG4\n";

/// 公钥 B，轮换后的新键。
pub const KEY_B_PUBLIC: &str = "untrusted comment: Runba market key 0910FECB6AEDF624\nRWQk9u1qy/4QCSmsuuFBvMrwsi4alNNNC8c2HlJtC/4SyJeUvJMilm3X\n";

/// 公钥 C，已撤销的键。
pub const KEY_C_PUBLIC: &str = "untrusted comment: Runba market key A6757F2319623903\nRWQDOWIZI391piVDuS/xCVURR2rcg2nbbdyTNmWhGXjdoUBO4QZsqVWd\n";

/// 文档公开向量的目录字节，便于逐字节核对。
pub const DOCUMENTED_CATALOG_HEX: &str = "7b0a202022736368656d6156657273696f6e223a20312c0a20202273657175656e6365223a20372c0a202022706c7567696e73223a205b5d0a7d0a";

/// 文档公开向量的目录摘要。
pub const DOCUMENTED_DIGEST_HEX: &str = "ebc41671c26f5a53c538851b4cd0850b7ebdd0d8ffb4f32c51eeb7fc87c0fc2f";

/// 文档公开向量的 key id（展示序）。
pub const DOCUMENTED_KEY_ID_HEX: &str = "4C476354A75A4756";

/// 文档公开向量的 key id（磁盘字节序十六进制）。
pub const DOCUMENTED_KEY_ID_BYTES_HEX: &str = "56475aa75463474c";

/// 文档公开向量的签名文件，也作为正常签名文本的基准。
pub const SIG_A7: &str = "untrusted comment: Runba market catalog signature\nRWRWR1qnVGNHTD036LrltsBQELpZjegT69LXjaqNfZYaTkG6VovDn3+XmlEm+q1dg7DsdfmRHCfJ1LsrN4uFhyDHhJVEDp+ikwg=\ntrusted comment: runba-market catalog sequence=7\n5rC+cHIhtXlb1kOcwEhXclAFNbZ3PbBhXt4KaYAfckTVUPJe8FrWo9gdkiChBdswSDL4X3FtMf4Lch7+/0anBA==\n";

/// 同一签名的 CRLF 版本：读取时容忍，字节布局不变。
pub const SIG_A7_CRLF: &str = "untrusted comment: Runba market catalog signature\r\nRWRWR1qnVGNHTD036LrltsBQELpZjegT69LXjaqNfZYaTkG6VovDn3+XmlEm+q1dg7DsdfmRHCfJ1LsrN4uFhyDHhJVEDp+ikwg=\r\ntrusted comment: runba-market catalog sequence=7\r\n5rC+cHIhtXlb1kOcwEhXclAFNbZ3PbBhXt4KaYAfckTVUPJe8FrWo9gdkiChBdswSDL4X3FtMf4Lch7+/0anBA==\r\n";

/// 同一签名去掉最后一个换行。
pub const SIG_A7_NO_FINAL_NEWLINE: &str = "untrusted comment: Runba market catalog signature\nRWRWR1qnVGNHTD036LrltsBQELpZjegT69LXjaqNfZYaTkG6VovDn3+XmlEm+q1dg7DsdfmRHCfJ1LsrN4uFhyDHhJVEDp+ikwg=\ntrusted comment: runba-market catalog sequence=7\n5rC+cHIhtXlb1kOcwEhXclAFNbZ3PbBhXt4KaYAfckTVUPJe8FrWo9gdkiChBdswSDL4X3FtMf4Lch7+/0anBA==";

/// 预哈希 `ED` 算法标签：本契约拒绝。
pub const SIG_A7_ED_TAG: &str = "untrusted comment: Runba market catalog signature\nRURWR1qnVGNHTD036LrltsBQELpZjegT69LXjaqNfZYaTkG6VovDn3+XmlEm+q1dg7DsdfmRHCfJ1LsrN4uFhyDHhJVEDp+ikwg=\ntrusted comment: runba-market catalog sequence=7\n5rC+cHIhtXlb1kOcwEhXclAFNbZ3PbBhXt4KaYAfckTVUPJe8FrWo9gdkiChBdswSDL4X3FtMf4Lch7+/0anBA==\n";

/// 非规范 Base64：解码字节相同，但补齐位非零。
pub const SIG_A7_NONCANONICAL_BASE64: &str = "untrusted comment: Runba market catalog signature\nRWRWR1qnVGNHTD036LrltsBQELpZjegT69LXjaqNfZYaTkG6VovDn3+XmlEm+q1dg7DsdfmRHCfJ1LsrN4uFhyDHhJVEDp+ikwh=\ntrusted comment: runba-market catalog sequence=7\n5rC+cHIhtXlb1kOcwEhXclAFNbZ3PbBhXt4KaYAfckTVUPJe8FrWo9gdkiChBdswSDL4X3FtMf4Lch7+/0anBA==\n";

/// 全局签名被替换为 64 个零字节。
pub const SIG_A7_ZERO_GLOBAL: &str = "untrusted comment: Runba market catalog signature\nRWRWR1qnVGNHTD036LrltsBQELpZjegT69LXjaqNfZYaTkG6VovDn3+XmlEm+q1dg7DsdfmRHCfJ1LsrN4uFhyDHhJVEDp+ikwg=\ntrusted comment: runba-market catalog sequence=7\nAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA==\n";

/// 文档公开向量（序号 7）。
pub const A7: Vector = Vector {
    catalog_hex: "7b0a202022736368656d6156657273696f6e223a20312c0a20202273657175656e6365223a20372c0a202022706c7567696e73223a205b5d0a7d0a",
    signature: SIG_A7,
    digest_hex: "ebc41671c26f5a53c538851b4cd0850b7ebdd0d8ffb4f32c51eeb7fc87c0fc2f",
    sequence: 7,
    key_id_hex: "4C476354A75A4756",
};

/// 多行 LF 目录（序号 8）。
pub const A8_LF: Vector = Vector {
    catalog_hex: "7b0a202022736368656d6156657273696f6e223a20312c0a20202273657175656e6365223a20382c0a202022706c7567696e73223a205b0a202020207b20226964223a202272756e62612e63616c63756c61746f7222207d0a20205d0a7d0a",
    signature: "untrusted comment: Runba market catalog signature\nRWRWR1qnVGNHTIvHVJHMmbJkWRb2MrSz5UmckjvWebyyrKtoPjg/CuKMKwvyPm5vJLTHpMCdkvBJ0LmNOyBpadUJVcSbNty90wU=\ntrusted comment: runba-market catalog sequence=8\nuqWBrToCQO9G9fEmesOGyPF3ZO6qch0Qkt6WFoZaSMDYT48VV2d3bw43CelD8JXVvzxYMxvJVCEtznBvV4fdDQ==\n",
    digest_hex: "664bf0868abdaf6464cd3ef8bd60923698a17d3d1bfa4c6add5317375615eb49",
    sequence: 8,
    key_id_hex: "4C476354A75A4756",
};

/// CRLF 目录：换行属于被签字节（序号 9）。
pub const A9_CRLF: Vector = Vector {
    catalog_hex: "7b0d0a202022736368656d6156657273696f6e223a20312c0d0a20202273657175656e6365223a20392c0d0a202022706c7567696e73223a205b5d0d0a7d0d0a",
    signature: "untrusted comment: Runba market catalog signature\nRWRWR1qnVGNHTAcfrcoNZAuxMz7MacQXSP2Q9IjkQwp5MsVBpF0PmHgFPYEIQIlA27LAuHLfX05tifhvJ+hQWbetqQ5hiwCEpgU=\ntrusted comment: runba-market catalog sequence=9\nt2gHicoiVg4pzI+4SozfeIpwFLi9v+wnLZd4YY6E39QuKwSHQKMPd9bZo15PMowF2QNSj+7m1YW9Fimg2bk6AQ==\n",
    digest_hex: "ea592d2aac31cd8ccb71a2284199aa8c4d64ac9822419a644973a88337b6a69c",
    sequence: 9,
    key_id_hex: "4C476354A75A4756",
};

/// 轮换前的旧键（序号 3）。
pub const B3: Vector = Vector {
    catalog_hex: "7b22736368656d6156657273696f6e223a312c2273657175656e6365223a332c22706c7567696e73223a5b5d7d0a",
    signature: "untrusted comment: Runba market catalog signature\nRWQk9u1qy/4QCchNqUuMAeLhn72yDRw4cALUy7NIWnZscIrxDgHhh2oKzRmsStytzkAZrSzX4hLOc3JyFJ1Y4MA7uvjWH45yHwU=\ntrusted comment: runba-market catalog sequence=3\nfWq3O9/Gw7tDAKOJujOyPlV8DE3UXlWFiceDjWs4tF1TNe6v0elbpeVjhlKe/hT+tiBsxYc2eBMow+YX9iC/CA==\n",
    digest_hex: "26e031f3a3b1d83674abddabaf218b5b62ee80a636f21f3c6bf056cc1f53dcb3",
    sequence: 3,
    key_id_hex: "0910FECB6AEDF624",
};

/// 新键签发的新序号（序号 20）。
pub const B20: Vector = Vector {
    catalog_hex: "7b22736368656d6156657273696f6e223a312c2273657175656e6365223a32302c22706c7567696e73223a5b7b226964223a2272756e62612e6a736f6e2d656469746f72227d5d7d0a",
    signature: "untrusted comment: Runba market catalog signature\nRWQk9u1qy/4QCRgmabqyywDCJPiXWIAlDqNIndvSuZF1t5IlYjZhSBeEwu5gkJAWk3QA0qx+XasVt6N7kV3OpT8Fm7h1lCAgGAU=\ntrusted comment: runba-market catalog sequence=20\nwcInrRL/z6hFj7ebIrGx2cD7wGEljhX99fwcMJs8ntcqteDZ4rNyCNzXRsq9SQ8p4uwwBKrR+L2JhHwuRsFVAw==\n",
    digest_hex: "3165947325f847aed7b10c3084afac220fe08f1061768e141e5be089d906e682",
    sequence: 20,
    key_id_hex: "0910FECB6AEDF624",
};

/// 同序不同字节：用于冲突检测（序号 20）。
pub const B20_ALT: Vector = Vector {
    catalog_hex: "7b22736368656d6156657273696f6e223a20312c202273657175656e6365223a2032302c2022706c7567696e73223a205b7b226964223a2272756e62612e6a736f6e2d656469746f72227d5d7d0a",
    signature: "untrusted comment: Runba market catalog signature\nRWQk9u1qy/4QCQaizyjwI3+aEM5kXG8eYGGeolwtMZV2fMd9zjm+0yib43/YhkshSthOn9xr6gilEX1wEDpl3DASLsb3Pg5ntAU=\ntrusted comment: runba-market catalog sequence=20\n3okJjZRwNLlsnpPgiZNXqtFk5LgYkaMMs+FTgb75tsvgYT6RxQxIdQbw85NvZZx7zofLZ6kXXksAHIrinGVSBw==\n",
    digest_hex: "440f5dffd2a26463369d9a7bbe1fe9cac5433311ba3a43f7d75f2ccabdbf2aea",
    sequence: 20,
    key_id_hex: "0910FECB6AEDF624",
};

/// 已撤销的键（序号 40）。
pub const C40: Vector = Vector {
    catalog_hex: "7b22736368656d6156657273696f6e223a312c2273657175656e6365223a34302c22706c7567696e73223a5b5d7d0a",
    signature: "untrusted comment: Runba market catalog signature\nRWQDOWIZI391plBNsOJAWOMjEn725tAPwQux1KpUbcabuNcxd0X1pbpgskOI+/3VpdU+tkDxWEetp8HNw+anTPFXRwTR2y+tgAA=\ntrusted comment: runba-market catalog sequence=40\nYRlbuBlg6eiHlarl3sMI5OnJhYaT/38pzGO6KzvpVb4Z7I2nyR3SI+L4rwrFO/ryp7fU/6xXIUMwGtriQaOpDA==\n",
    digest_hex: "be57d417f41ffe4b70ae99a9b87e0ccd19d46a79f0f2023c1777d57d42ee7ab7",
    sequence: 40,
    key_id_hex: "A6757F2319623903",
};
