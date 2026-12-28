//! Pure-Rust UAX #29 Extended Grapheme Cluster boundary iterator replacing `unicode-segmentation`.

use std::iter::FusedIterator;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Gcb {
    Other,
    Cr,
    Lf,
    Control,
    Extend,
    Zwj,
    RegionalIndicator,
    Prepend,
    SpacingMark,
    L,
    V,
    T,
    Lv,
    Lvt,
    ExtPict,
}

#[inline]
fn in_ranges(cp: u32, ranges: &[(u32, u32)]) -> bool {
    ranges
        .binary_search_by(|&(start, end)| {
            if cp < start {
                std::cmp::Ordering::Greater
            } else if cp > end {
                std::cmp::Ordering::Less
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

fn is_regional_indicator(cp: u32) -> bool {
    (0x1F1E6..=0x1F1FF).contains(&cp)
}

fn is_prepend(cp: u32) -> bool {
    matches!(
        cp,
        0x0600..=0x0605
            | 0x06DD
            | 0x070F
            | 0x0890..=0x0891
            | 0x08E2
            | 0x0D4E
            | 0x110BD
            | 0x110CD
            | 0x111C2..=0x111C3
            | 0x1193F
            | 0x11941
            | 0x11A3A
            | 0x11A84..=0x11A89
            | 0x11D46
            | 0x11F02
    )
}

fn is_control(cp: u32) -> bool {
    (cp <= 0x001F && cp != 0x000A && cp != 0x000D)
        || (0x007F..=0x009F).contains(&cp)
        || matches!(
            cp,
            0x00AD
                | 0x061C
                | 0x180E
                | 0x200B
                | 0x200E..=0x200F
                | 0x2028..=0x202E
                | 0x2060..=0x2064
                | 0x2066..=0x206F
                | 0xFEFF
                | 0xFFF9..=0xFFFB
                | 0x13430..=0x1343F
                | 0x1BCA0..=0x1BCA3
                | 0x1D173..=0x1D17A
                | 0xE0001
        )
}

fn is_extended_pictographic(cp: u32) -> bool {
    const RANGES: &[(u32, u32)] = &[
        (0x00A9, 0x00A9),
        (0x00AE, 0x00AE),
        (0x203C, 0x203C),
        (0x2049, 0x2049),
        (0x2122, 0x2122),
        (0x2139, 0x2139),
        (0x2194, 0x2199),
        (0x21A9, 0x21AA),
        (0x231A, 0x231B),
        (0x2328, 0x2328),
        (0x23CF, 0x23CF),
        (0x23E9, 0x23F3),
        (0x23F8, 0x23FA),
        (0x24C2, 0x24C2),
        (0x25AA, 0x25AB),
        (0x25B6, 0x25B6),
        (0x25C0, 0x25C0),
        (0x25FB, 0x25FE),
        (0x2600, 0x27BF),
        (0x2934, 0x2935),
        (0x2B05, 0x2B07),
        (0x2B1B, 0x2B1C),
        (0x2B50, 0x2B50),
        (0x2B55, 0x2B55),
        (0x3030, 0x3030),
        (0x303D, 0x303D),
        (0x3297, 0x3297),
        (0x3299, 0x3299),
        (0x1F000, 0x1FAFF),
    ];
    in_ranges(cp, RANGES)
}

fn is_extend(cp: u32) -> bool {
    const RANGES: &[(u32, u32)] = &[
        (0x0300, 0x036F),
        (0x0483, 0x0489),
        (0x0591, 0x05BD),
        (0x05BF, 0x05BF),
        (0x05C1, 0x05C2),
        (0x05C4, 0x05C5),
        (0x05C7, 0x05C7),
        (0x0610, 0x061A),
        (0x064B, 0x065F),
        (0x0670, 0x0670),
        (0x06D6, 0x06DC),
        (0x06DF, 0x06E4),
        (0x06E7, 0x06E8),
        (0x06EA, 0x06ED),
        (0x0711, 0x0711),
        (0x0730, 0x074A),
        (0x07A6, 0x07B0),
        (0x07EB, 0x07F3),
        (0x07FD, 0x07FD),
        (0x0816, 0x0819),
        (0x081B, 0x0823),
        (0x0825, 0x0827),
        (0x0829, 0x082D),
        (0x0859, 0x085B),
        (0x0898, 0x089F),
        (0x08CA, 0x08E1),
        (0x08E3, 0x0902),
        (0x093A, 0x093A),
        (0x093C, 0x093C),
        (0x0941, 0x0948),
        (0x094D, 0x094D),
        (0x0951, 0x0957),
        (0x0962, 0x0963),
        (0x0981, 0x0981),
        (0x09BC, 0x09BC),
        (0x09BE, 0x09BE),
        (0x09C1, 0x09C4),
        (0x09CD, 0x09CD),
        (0x09D7, 0x09D7),
        (0x09E2, 0x09E3),
        (0x09FE, 0x09FE),
        (0x0A01, 0x0A02),
        (0x0A3C, 0x0A3C),
        (0x0A41, 0x0A42),
        (0x0A47, 0x0A48),
        (0x0A4B, 0x0A4D),
        (0x0A51, 0x0A51),
        (0x0A70, 0x0A71),
        (0x0A75, 0x0A75),
        (0x0A81, 0x0A82),
        (0x0ABC, 0x0ABC),
        (0x0AC1, 0x0AC5),
        (0x0AC7, 0x0AC8),
        (0x0ACD, 0x0ACD),
        (0x0AE2, 0x0AE3),
        (0x0AFA, 0x0AFF),
        (0x0B01, 0x0B01),
        (0x0B3C, 0x0B3C),
        (0x0B3E, 0x0B3F),
        (0x0B41, 0x0B44),
        (0x0B4D, 0x0B4D),
        (0x0B55, 0x0B57),
        (0x0B62, 0x0B63),
        (0x0B82, 0x0B82),
        (0x0BBE, 0x0BBE),
        (0x0BC0, 0x0BC0),
        (0x0BCD, 0x0BCD),
        (0x0BD7, 0x0BD7),
        (0x0C00, 0x0C00),
        (0x0C04, 0x0C04),
        (0x0C3C, 0x0C3C),
        (0x0C3E, 0x0C40),
        (0x0C46, 0x0C48),
        (0x0C4A, 0x0C4D),
        (0x0C55, 0x0C56),
        (0x0C62, 0x0C63),
        (0x0C81, 0x0C81),
        (0x0CBC, 0x0CBC),
        (0x0CBF, 0x0CBF),
        (0x0CC2, 0x0CC2),
        (0x0CC6, 0x0CC6),
        (0x0CCC, 0x0CCD),
        (0x0CD5, 0x0CD6),
        (0x0CE2, 0x0CE3),
        (0x0D00, 0x0D01),
        (0x0D3B, 0x0D3C),
        (0x0D3E, 0x0D3E),
        (0x0D41, 0x0D44),
        (0x0D4D, 0x0D4D),
        (0x0D57, 0x0D57),
        (0x0D62, 0x0D63),
        (0x0DCA, 0x0DCA),
        (0x0DCF, 0x0DCF),
        (0x0DD2, 0x0DD4),
        (0x0DD6, 0x0DD6),
        (0x0DDF, 0x0DDF),
        (0x0E31, 0x0E31),
        (0x0E34, 0x0E3A),
        (0x0E47, 0x0E4E),
        (0x0EB1, 0x0EB1),
        (0x0EB4, 0x0EBC),
        (0x0EC8, 0x0ECE),
        (0x0F18, 0x0F19),
        (0x0F35, 0x0F35),
        (0x0F37, 0x0F37),
        (0x0F39, 0x0F39),
        (0x0F71, 0x0F7E),
        (0x0F80, 0x0F84),
        (0x0F86, 0x0F87),
        (0x0F8D, 0x0F97),
        (0x0F99, 0x0FBC),
        (0x0FC6, 0x0FC6),
        (0x102D, 0x1030),
        (0x1032, 0x1037),
        (0x1039, 0x103A),
        (0x103D, 0x103E),
        (0x1058, 0x1059),
        (0x105E, 0x1060),
        (0x1071, 0x1074),
        (0x1082, 0x1082),
        (0x1085, 0x1086),
        (0x108D, 0x108D),
        (0x109D, 0x109D),
        (0x135D, 0x135F),
        (0x1712, 0x1714),
        (0x1732, 0x1733),
        (0x1752, 0x1753),
        (0x1772, 0x1773),
        (0x17B4, 0x17B5),
        (0x17B7, 0x17BD),
        (0x17C6, 0x17C6),
        (0x17C9, 0x17D3),
        (0x17DD, 0x17DD),
        (0x180B, 0x180D),
        (0x180F, 0x180F),
        (0x1885, 0x1886),
        (0x18A9, 0x18A9),
        (0x1920, 0x1922),
        (0x1927, 0x1928),
        (0x1932, 0x1932),
        (0x1939, 0x193B),
        (0x1A17, 0x1A18),
        (0x1A1B, 0x1A1B),
        (0x1A56, 0x1A56),
        (0x1A58, 0x1A5E),
        (0x1A60, 0x1A60),
        (0x1A62, 0x1A62),
        (0x1A65, 0x1A6C),
        (0x1A73, 0x1A7C),
        (0x1A7F, 0x1A7F),
        (0x1AB0, 0x1ACE),
        (0x1B00, 0x1B03),
        (0x1B34, 0x1B34),
        (0x1B36, 0x1B3A),
        (0x1B3C, 0x1B3C),
        (0x1B42, 0x1B42),
        (0x1B6B, 0x1B73),
        (0x1B80, 0x1B81),
        (0x1BA2, 0x1BA5),
        (0x1BA8, 0x1BA9),
        (0x1BAB, 0x1BAD),
        (0x1BE6, 0x1BE6),
        (0x1BE8, 0x1BE9),
        (0x1BED, 0x1BED),
        (0x1BEF, 0x1BF1),
        (0x1C2C, 0x1C33),
        (0x1C36, 0x1C37),
        (0x1CD0, 0x1CD2),
        (0x1CD4, 0x1CE0),
        (0x1CE2, 0x1CE8),
        (0x1CED, 0x1CED),
        (0x1CF4, 0x1CF4),
        (0x1CF8, 0x1CF9),
        (0x1DC0, 0x1DFF),
        (0x200C, 0x200C),
        (0x20D0, 0x20F0),
        (0x2CEF, 0x2CF1),
        (0x2D7F, 0x2D7F),
        (0x2DE0, 0x2DFF),
        (0x302A, 0x302F),
        (0x3099, 0x309A),
        (0xA66F, 0xA672),
        (0xA674, 0xA67D),
        (0xA69E, 0xA69F),
        (0xA6F0, 0xA6F1),
        (0xA802, 0xA802),
        (0xA806, 0xA806),
        (0xA80B, 0xA80B),
        (0xA825, 0xA826),
        (0xA82C, 0xA82C),
        (0xA8C4, 0xA8C5),
        (0xA8E0, 0xA8F1),
        (0xA8FF, 0xA8FF),
        (0xA926, 0xA92D),
        (0xA947, 0xA951),
        (0xA980, 0xA982),
        (0xA9B3, 0xA9B3),
        (0xA9B6, 0xA9B9),
        (0xA9BC, 0xA9BD),
        (0xA9E5, 0xA9E5),
        (0xAA29, 0xAA2E),
        (0xAA31, 0xAA32),
        (0xAA35, 0xAA36),
        (0xAA43, 0xAA43),
        (0xAA4C, 0xAA4C),
        (0xAA7C, 0xAA7C),
        (0xAAB0, 0xAAB0),
        (0xAAB2, 0xAAB4),
        (0xAAB7, 0xAAB8),
        (0xAABE, 0xAABF),
        (0xAAC1, 0xAAC1),
        (0xAAEC, 0xAAED),
        (0xAAF6, 0xAAF6),
        (0xABE5, 0xABE5),
        (0xABE8, 0xABE8),
        (0xABED, 0xABED),
        (0xFB1E, 0xFB1E),
        (0xFE00, 0xFE0F),
        (0xFE20, 0xFE2F),
        (0xFF9E, 0xFF9F),
        (0x101FD, 0x101FD),
        (0x102E0, 0x102E0),
        (0x10376, 0x1037A),
        (0x10A01, 0x10A03),
        (0x10A05, 0x10A06),
        (0x10A0C, 0x10A0F),
        (0x10A38, 0x10A3A),
        (0x10A3F, 0x10A3F),
        (0x10AE5, 0x10AE6),
        (0x10D24, 0x10D27),
        (0x10EAB, 0x10EAC),
        (0x10F46, 0x10F50),
        (0x10F82, 0x10F85),
        (0x11001, 0x11001),
        (0x11038, 0x11046),
        (0x11070, 0x11070),
        (0x11073, 0x11074),
        (0x1107F, 0x11081),
        (0x110B3, 0x110B6),
        (0x110B9, 0x110BA),
        (0x110C2, 0x110C2),
        (0x11100, 0x11102),
        (0x11127, 0x1112B),
        (0x1112D, 0x11134),
        (0x11173, 0x11173),
        (0x11180, 0x11181),
        (0x111B6, 0x111BE),
        (0x111C9, 0x111CC),
        (0x111CF, 0x111CF),
        (0x1122F, 0x11231),
        (0x11234, 0x11234),
        (0x11236, 0x11237),
        (0x1123E, 0x1123E),
        (0x112DF, 0x112DF),
        (0x112E3, 0x112EA),
        (0x11300, 0x11301),
        (0x1133B, 0x1133C),
        (0x1133E, 0x1133E),
        (0x11340, 0x11340),
        (0x11357, 0x11357),
        (0x11366, 0x1136C),
        (0x11370, 0x11374),
        (0x11438, 0x1143F),
        (0x11442, 0x11444),
        (0x11446, 0x11446),
        (0x1145E, 0x1145E),
        (0x114B0, 0x114B0),
        (0x114B3, 0x114B8),
        (0x114BA, 0x114BA),
        (0x114BD, 0x114BD),
        (0x114BF, 0x114C0),
        (0x114C2, 0x114C3),
        (0x115AF, 0x115AF),
        (0x115B2, 0x115B5),
        (0x115BC, 0x115BD),
        (0x115BF, 0x115C0),
        (0x115DC, 0x115DD),
        (0x11633, 0x1163A),
        (0x1163D, 0x1163D),
        (0x1163F, 0x11640),
        (0x116AB, 0x116AB),
        (0x116AD, 0x116AD),
        (0x116B0, 0x116B5),
        (0x116B7, 0x116B7),
        (0x1171D, 0x1171F),
        (0x11722, 0x11725),
        (0x11727, 0x1172B),
        (0x1182F, 0x11837),
        (0x11839, 0x1183A),
        (0x1193B, 0x1193C),
        (0x1193E, 0x1193E),
        (0x11943, 0x11943),
        (0x119D4, 0x119D7),
        (0x119DA, 0x119DB),
        (0x119E0, 0x119E0),
        (0x11A01, 0x11A0A),
        (0x11A33, 0x11A38),
        (0x11A3B, 0x11A3E),
        (0x11A47, 0x11A47),
        (0x11A51, 0x11A56),
        (0x11A59, 0x11A5B),
        (0x11A8A, 0x11A96),
        (0x11A98, 0x11A99),
        (0x11C30, 0x11C36),
        (0x11C38, 0x11C3D),
        (0x11C3F, 0x11C3F),
        (0x11C92, 0x11CA7),
        (0x11CAA, 0x11CB0),
        (0x11CB2, 0x11CB3),
        (0x11CB5, 0x11CB6),
        (0x11D31, 0x11D36),
        (0x11D3A, 0x11D3A),
        (0x11D3C, 0x11D3D),
        (0x11D3F, 0x11D45),
        (0x11D47, 0x11D47),
        (0x11D90, 0x11D91),
        (0x11D95, 0x11D95),
        (0x11D97, 0x11D97),
        (0x11EF3, 0x11EF4),
        (0x11F00, 0x11F01),
        (0x11F36, 0x11F3A),
        (0x11F40, 0x11F42),
        (0x13440, 0x13440),
        (0x13447, 0x13455),
        (0x16AF0, 0x16AF4),
        (0x16B30, 0x16B36),
        (0x16F4F, 0x16F4F),
        (0x16F8F, 0x16F92),
        (0x16FE4, 0x16FE4),
        (0x1BC9D, 0x1BC9E),
        (0x1CF00, 0x1CF2D),
        (0x1CF30, 0x1CF46),
        (0x1D165, 0x1D169),
        (0x1D16D, 0x1D172),
        (0x1D17B, 0x1D182),
        (0x1D185, 0x1D18B),
        (0x1D1AA, 0x1D1AD),
        (0x1D242, 0x1D244),
        (0x1DA00, 0x1DA36),
        (0x1DA3B, 0x1DA6C),
        (0x1DA75, 0x1DA75),
        (0x1DA84, 0x1DA84),
        (0x1DA9B, 0x1DA9F),
        (0x1DAA1, 0x1DAAF),
        (0x1E000, 0x1E006),
        (0x1E008, 0x1E018),
        (0x1E01B, 0x1E021),
        (0x1E023, 0x1E024),
        (0x1E026, 0x1E02A),
        (0x1E08F, 0x1E08F),
        (0x1E130, 0x1E136),
        (0x1E2AE, 0x1E2AE),
        (0x1E2EC, 0x1E2EF),
        (0x1E4EC, 0x1E4EF),
        (0x1E8D0, 0x1E8D6),
        (0x1E944, 0x1E94A),
        (0x1F3FB, 0x1F3FF),
        (0xE0020, 0xE007F),
        (0xE0100, 0xE01EF),
    ];
    in_ranges(cp, RANGES)
}

fn is_spacing_mark(cp: u32) -> bool {
    const RANGES: &[(u32, u32)] = &[
        (0x0903, 0x0903),
        (0x093B, 0x093B),
        (0x093E, 0x0940),
        (0x0949, 0x094C),
        (0x094E, 0x094F),
        (0x0982, 0x0983),
        (0x09BF, 0x09C0),
        (0x09C7, 0x09C8),
        (0x09CB, 0x09CC),
        (0x0A03, 0x0A03),
        (0x0A3E, 0x0A40),
        (0x0A83, 0x0A83),
        (0x0ABE, 0x0AC0),
        (0x0AC9, 0x0AC9),
        (0x0ACB, 0x0ACC),
        (0x0B02, 0x0B03),
        (0x0B40, 0x0B40),
        (0x0B47, 0x0B48),
        (0x0B4B, 0x0B4C),
        (0x0BBF, 0x0BBF),
        (0x0BC1, 0x0BC2),
        (0x0BC6, 0x0BC8),
        (0x0BCA, 0x0BCC),
        (0x0C01, 0x0C03),
        (0x0C41, 0x0C44),
        (0x0C82, 0x0C83),
        (0x0CBE, 0x0CBE),
        (0x0CC0, 0x0CC1),
        (0x0CC3, 0x0CC4),
        (0x0CC7, 0x0CC8),
        (0x0CCA, 0x0CCB),
        (0x0D02, 0x0D03),
        (0x0D3F, 0x0D40),
        (0x0D46, 0x0D48),
        (0x0D4A, 0x0D4C),
        (0x0D82, 0x0D83),
        (0x0DD0, 0x0DD1),
        (0x0DD8, 0x0DDD),
        (0x0DF2, 0x0DF3),
        (0x0E33, 0x0E33),
        (0x0EB3, 0x0EB3),
        (0x0F3E, 0x0F3F),
        (0x0F7F, 0x0F7F),
        (0x1031, 0x1031),
        (0x103B, 0x103C),
        (0x1056, 0x1057),
        (0x1084, 0x1084),
        (0x17B6, 0x17B6),
        (0x17BE, 0x17C5),
        (0x17C7, 0x17C8),
        (0x1923, 0x1926),
        (0x1929, 0x192B),
        (0x1930, 0x1931),
        (0x1933, 0x1938),
        (0x1A19, 0x1A1A),
        (0x1A55, 0x1A55),
        (0x1A57, 0x1A57),
        (0x1A6D, 0x1A72),
        (0x1B04, 0x1B04),
        (0x1B35, 0x1B35),
        (0x1B3B, 0x1B3B),
        (0x1B3D, 0x1B41),
        (0x1B43, 0x1B44),
        (0x1B82, 0x1B82),
        (0x1BA1, 0x1BA1),
        (0x1BA6, 0x1BA7),
        (0x1BAA, 0x1BAA),
        (0x1BE7, 0x1BE7),
        (0x1BEA, 0x1BEC),
        (0x1BEE, 0x1BEE),
        (0x1BF2, 0x1BF3),
        (0x1C24, 0x1C2B),
        (0x1C34, 0x1C35),
        (0x1CE1, 0x1CE1),
        (0x1CF7, 0x1CF7),
        (0xA823, 0xA824),
        (0xA827, 0xA827),
        (0xA880, 0xA881),
        (0xA8B4, 0xA8C3),
        (0xA952, 0xA953),
        (0xA983, 0xA983),
        (0xA9B4, 0xA9B5),
        (0xA9BA, 0xA9BB),
        (0xA9BE, 0xA9C0),
        (0xAA2F, 0xAA30),
        (0xAA33, 0xAA34),
        (0xAA4D, 0xAA4D),
        (0xAA7B, 0xAA7B),
        (0xAA7D, 0xAA7D),
        (0xAAEB, 0xAAEB),
        (0xAAEE, 0xAAEF),
        (0xAAF5, 0xAAF5),
        (0xABE3, 0xABE4),
        (0xABE6, 0xABE7),
        (0xABE9, 0xABEA),
        (0xABEC, 0xABEC),
    ];
    in_ranges(cp, RANGES)
}

fn classify(ch: char) -> Gcb {
    let cp = ch as u32;
    if cp == 0x000D {
        return Gcb::Cr;
    }
    if cp == 0x000A {
        return Gcb::Lf;
    }
    if cp == 0x200D {
        return Gcb::Zwj;
    }
    if is_control(cp) {
        return Gcb::Control;
    }
    if (0x1100..=0x115F).contains(&cp) || (0xA960..=0xA97C).contains(&cp) {
        return Gcb::L;
    }
    if (0x1160..=0x11A7).contains(&cp) || (0xD7B0..=0xD7C6).contains(&cp) {
        return Gcb::V;
    }
    if (0x11A8..=0x11FF).contains(&cp) || (0xD7CB..=0xD7FB).contains(&cp) {
        return Gcb::T;
    }
    if (0xAC00..=0xD7A3).contains(&cp) {
        return if (cp - 0xAC00) % 28 == 0 {
            Gcb::Lv
        } else {
            Gcb::Lvt
        };
    }
    if is_regional_indicator(cp) {
        return Gcb::RegionalIndicator;
    }
    if is_prepend(cp) {
        return Gcb::Prepend;
    }
    if is_extend(cp) {
        return Gcb::Extend;
    }
    if is_spacing_mark(cp) {
        return Gcb::SpacingMark;
    }
    if is_extended_pictographic(cp) {
        return Gcb::ExtPict;
    }
    Gcb::Other
}

fn is_incb_linker(ch: char) -> bool {
    matches!(
        ch as u32,
        0x094D | 0x09CD | 0x0ACD | 0x0B4D | 0x0C4D | 0x0D4D | 0x1039 | 0x17D2 | 0x1A60 | 0x1B44
            | 0x1BAB | 0xA806 | 0xA9C0 | 0x11046 | 0x110B9 | 0x11133 | 0x111C0 | 0x11235
            | 0x1134D | 0x11442 | 0x114C2 | 0x115BF | 0x1163F | 0x116B6 | 0x11839 | 0x119E0
            | 0x11A34 | 0x11A47 | 0x11A99 | 0x11C3F | 0x11D45 | 0x11D97 | 0x11F42
    )
}

fn is_incb_consonant(ch: char) -> bool {
    let cp = ch as u32;
    (0x0915..=0x0939).contains(&cp)
        || (0x0958..=0x095F).contains(&cp)
        || (0x0995..=0x09B9).contains(&cp)
        || (0x0A95..=0x0AB9).contains(&cp)
        || (0x0B15..=0x0B39).contains(&cp)
        || (0x0B95..=0x0BB9).contains(&cp)
        || (0x0C15..=0x0C39).contains(&cp)
        || (0x0C95..=0x0CB9).contains(&cp)
        || (0x0D15..=0x0D3A).contains(&cp)
        || (0x1000..=0x1020).contains(&cp)
        || (0x1780..=0x17A2).contains(&cp)
        || (0x1B13..=0x1B33).contains(&cp)
}

/// Iterator over UAX #29 extended grapheme clusters in a `&str`.
pub struct Graphemes<'a> {
    s: &'a str,
    pos: usize,
    extended: bool,
}

impl<'a> Iterator for Graphemes<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<Self::Item> {
        if self.pos >= self.s.len() {
            return None;
        }
        let start = self.pos;
        let rest = &self.s[start..];
        let mut iter = rest.char_indices();
        let (_, first_ch) = iter.next()?;
        let mut prev = classify(first_ch);
        let mut end = first_ch.len_utf8();

        // State for GB11 (ExtPict Extend* ZWJ × ExtPict), GB12/13 (RI), GB9c (InCB)
        let mut ext_pict_zwj = false;
        let mut ext_pict_run = prev == Gcb::ExtPict;
        let mut ri_odd = prev == Gcb::RegionalIndicator;
        let mut incb_state = if is_incb_consonant(first_ch) { 1u8 } else { 0u8 };

        for (idx, ch) in iter {
            let cur = classify(ch);
            let mut join = false;

            // GB3: CR × LF
            if prev == Gcb::Cr && cur == Gcb::Lf {
                join = true;
            }
            // GB4 / GB5: break before/after Control | CR | LF
            else if matches!(prev, Gcb::Cr | Gcb::Lf | Gcb::Control)
                || matches!(cur, Gcb::Cr | Gcb::Lf | Gcb::Control)
            {
                join = false;
            }
            // GB6-GB8: Hangul syllable sequences
            else if (prev == Gcb::L && matches!(cur, Gcb::L | Gcb::V | Gcb::Lv | Gcb::Lvt))
                || (matches!(prev, Gcb::Lv | Gcb::V) && matches!(cur, Gcb::V | Gcb::T))
                || (matches!(prev, Gcb::Lvt | Gcb::T) && cur == Gcb::T)
            {
                join = true;
            }
            // GB9: × (Extend | ZWJ)
            else if matches!(cur, Gcb::Extend | Gcb::Zwj) {
                join = true;
            }
            // GB9a: × SpacingMark (extended only)
            else if self.extended && cur == Gcb::SpacingMark {
                join = true;
            }
            // GB9b: Prepend ×
            else if self.extended && prev == Gcb::Prepend {
                join = true;
            }
            // GB9c: InCB=Consonant [InCB=Extend|InCB=Linker]* InCB=Linker [InCB=Extend|InCB=Linker]* × InCB=Consonant
            else if self.extended && incb_state == 2 && is_incb_consonant(ch) {
                join = true;
            }
            // GB11: ExtPict Extend* ZWJ × ExtPict
            else if ext_pict_zwj && cur == Gcb::ExtPict {
                join = true;
            }
            // GB12 / GB13: sot (RI RI)* RI × RI
            else if prev == Gcb::RegionalIndicator && cur == Gcb::RegionalIndicator && ri_odd {
                join = true;
            }

            if !join {
                break;
            }

            end = idx + ch.len_utf8();

            // Update state trackers
            if cur == Gcb::Zwj && ext_pict_run {
                ext_pict_zwj = true;
            } else if cur == Gcb::Extend && ext_pict_run {
                // ext_pict_run stays true, ext_pict_zwj resets if not ZWJ immediately before ExtPict
                ext_pict_zwj = false;
            } else if cur == Gcb::ExtPict {
                ext_pict_run = true;
                ext_pict_zwj = false;
            } else {
                ext_pict_run = false;
                ext_pict_zwj = false;
            }

            if cur == Gcb::RegionalIndicator {
                ri_odd = !ri_odd;
            } else {
                ri_odd = false;
            }

            if is_incb_linker(ch) && incb_state >= 1 {
                incb_state = 2;
            } else if is_incb_consonant(ch) {
                incb_state = 1;
            } else if matches!(cur, Gcb::Extend | Gcb::Zwj) && incb_state >= 1 {
                // Keep incb_state (1 or 2)
            } else {
                incb_state = 0;
            }

            prev = cur;
        }

        self.pos = start + end;
        Some(&self.s[start..start + end])
    }
}

impl FusedIterator for Graphemes<'_> {}

pub struct GraphemeIndices<'a> {
    inner: Graphemes<'a>,
    base_ptr: usize,
}

impl<'a> Iterator for GraphemeIndices<'a> {
    type Item = (usize, &'a str);

    fn next(&mut self) -> Option<Self::Item> {
        let g = self.inner.next()?;
        let off = (g.as_ptr() as usize) - self.base_ptr;
        Some((off, g))
    }
}

impl FusedIterator for GraphemeIndices<'_> {}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Wb {
    Cr,
    Lf,
    Newline,
    Extend,
    Format,
    Zwj,
    RegionalIndicator,
    Katakana,
    HebrewLetter,
    ALetter,
    SingleQuote,
    DoubleQuote,
    MidNumLet,
    MidLetter,
    MidNum,
    Numeric,
    ExtendNumLet,
    WSegSpace,
    Other,
}

fn is_wb_format(cp: u32) -> bool {
    matches!(
        cp,
        0x00AD
            | 0x0600..=0x0605
            | 0x061C
            | 0x06DD
            | 0x070F
            | 0x0890..=0x0891
            | 0x08E2
            | 0x180E
            | 0x200E..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x2064
            | 0x2066..=0x206F
            | 0xFEFF
            | 0xFFF9..=0xFFFB
            | 0x110BD
            | 0x110CD
            | 0x13430..=0x1343F
            | 0x1BCA0..=0x1BCA3
            | 0x1D173..=0x1D17A
            | 0xE0001
    )
}

fn classify_wb(ch: char) -> Wb {
    let cp = ch as u32;
    if cp == 0x000D {
        return Wb::Cr;
    }
    if cp == 0x000A {
        return Wb::Lf;
    }
    if matches!(cp, 0x000B | 0x000C | 0x0085 | 0x2028 | 0x2029) {
        return Wb::Newline;
    }
    if cp == 0x200D {
        return Wb::Zwj;
    }
    if is_wb_format(cp) {
        return Wb::Format;
    }
    if is_extend(cp) || is_spacing_mark(cp) {
        return Wb::Extend;
    }
    if is_regional_indicator(cp) {
        return Wb::RegionalIndicator;
    }
    if cp == 0x0027 {
        return Wb::SingleQuote;
    }
    if cp == 0x0022 {
        return Wb::DoubleQuote;
    }
    if matches!(cp, 0x002E | 0x2018 | 0x2019 | 0x2024 | 0xFE52 | 0xFF07 | 0xFF0E) {
        return Wb::MidNumLet;
    }
    if matches!(
        cp,
        0x003A | 0x00B7 | 0x0387 | 0x055F | 0x05F4 | 0x2027 | 0xFE13 | 0xFE55 | 0xFF1A
    ) {
        return Wb::MidLetter;
    }
    if matches!(
        cp,
        0x002C | 0x003B | 0x037E | 0x0589 | 0x060C | 0x060D | 0x066C | 0x07F8 | 0x2044 | 0xFE10
            | 0xFE14 | 0xFE50 | 0xFE54 | 0xFF0C | 0xFF1B
    ) {
        return Wb::MidNum;
    }
    if cp == 0x005F || matches!(cp, 0x203F | 0x2040 | 0x2054 | 0xFE33 | 0xFE34 | 0xFE4D..=0xFE4F | 0xFF3F) {
        return Wb::ExtendNumLet;
    }
    if matches!(
        cp,
        0x30A0..=0x30FF | 0x31F0..=0x31FF | 0x32D0..=0x32FE | 0x3300..=0x3357 | 0xFF66..=0xFF9D | 0x1B000..=0x1B16F | 0x1AFF0..=0x1AFFF
    ) {
        return Wb::Katakana;
    }
    if (0x05D0..=0x05F2).contains(&cp) {
        return Wb::HebrewLetter;
    }
    if ch.is_numeric() {
        return Wb::Numeric;
    }
    // WSegSpace: whitespace other than newlines
    if matches!(
        cp,
        0x0020 | 0x0009 | 0x1680 | 0x2000..=0x200A | 0x205F | 0x3000
    ) {
        return Wb::WSegSpace;
    }
    if ch.is_alphabetic() {
        // CJK unified ideographs & Hangul syllables break between characters in UAX #29
        // unless Katakana/Hangul/ALetter, wait: in Unicode SA/CJK scripts, Ideographic breaks,
        // while Alphabetic non-ideographic is ALetter.
        if (0x4E00..=0x9FFF).contains(&cp)
            || (0x3400..=0x4DBF).contains(&cp)
            || (0xF900..=0xFAFF).contains(&cp)
            || (0x20000..=0x2EBFF).contains(&cp)
            || (0x3040..=0x309F).contains(&cp)
            || (0x0E00..=0x0E7F).contains(&cp)
        {
            return Wb::Other;
        }
        return Wb::ALetter;
    }
    Wb::Other
}

fn is_ahletter(wb: Wb) -> bool {
    matches!(wb, Wb::ALetter | Wb::HebrewLetter)
}

fn is_midletter_like(wb: Wb) -> bool {
    matches!(wb, Wb::MidLetter | Wb::MidNumLet | Wb::SingleQuote)
}

fn is_midnum_like(wb: Wb) -> bool {
    matches!(wb, Wb::MidNum | Wb::MidNumLet | Wb::SingleQuote)
}

pub struct SplitWordBounds<'a> {
    s: &'a str,
    pos: usize,
}

impl<'a> Iterator for SplitWordBounds<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<Self::Item> {
        if self.pos >= self.s.len() {
            return None;
        }
        let start = self.pos;
        let rest = &self.s[start..];
        let mut iter = rest.char_indices().peekable();

        let first_ch = iter.next()?.1;
        let mut prev_pos_end = first_ch.len_utf8();
        let first_wb = classify_wb(first_ch);

        // Helper closure: peek next non-(Extend|Format|Zwj) class + its byte index
        let next_meaningful = |slice: &str, from: usize| -> Option<(usize, char, Wb)> {
            for (rel, ch) in slice[from..].char_indices() {
                let wb = classify_wb(ch);
                if !matches!(wb, Wb::Extend | Wb::Format | Wb::Zwj) {
                    return Some((from + rel, ch, wb));
                }
            }
            None
        };

        let mut prev_wb = first_wb;
        let mut ri_odd = first_wb == Wb::RegionalIndicator;

        while let Some(&(_, ch)) = iter.peek() {
            let cur_pos = rest.len()
                - rest[prev_pos_end..].len();
            let cur_wb = classify_wb(ch);
            let cur_len = ch.len_utf8();

            // WB3: CR x LF
            if prev_wb == Wb::Cr && cur_wb == Wb::Lf {
                iter.next();
                prev_pos_end = cur_pos + cur_len;
                prev_wb = cur_wb;
                continue;
            }
            // WB3a / WB3b: break before/after Newline, CR, LF
            if matches!(prev_wb, Wb::Newline | Wb::Cr | Wb::Lf)
                || matches!(cur_wb, Wb::Newline | Wb::Cr | Wb::Lf)
            {
                break;
            }
            // WB3c: ZWJ x ExtPict
            if prev_wb == Wb::Zwj && is_extended_pictographic(ch as u32) {
                iter.next();
                prev_pos_end = cur_pos + cur_len;
                prev_wb = cur_wb;
                continue;
            }
            // WB3d: WSegSpace x WSegSpace
            if prev_wb == Wb::WSegSpace && cur_wb == Wb::WSegSpace {
                iter.next();
                prev_pos_end = cur_pos + cur_len;
                prev_wb = cur_wb;
                continue;
            }
            // WB4: X (Extend | Format | ZWJ)* -> X
            if matches!(cur_wb, Wb::Extend | Wb::Format | Wb::Zwj) {
                iter.next();
                prev_pos_end = cur_pos + cur_len;
                if cur_wb == Wb::Zwj {
                    prev_wb = Wb::Zwj;
                }
                continue;
            }
            // WB5: AHLetter x AHLetter
            if is_ahletter(prev_wb) && is_ahletter(cur_wb) {
                iter.next();
                prev_pos_end = cur_pos + cur_len;
                prev_wb = cur_wb;
                continue;
            }
            // WB6 / WB7: AHLetter x (MidLetter | MidNumLetQ) AHLetter
            if is_ahletter(prev_wb)
                && is_midletter_like(cur_wb)
                && next_meaningful(rest, cur_pos + cur_len).is_some_and(|(_, _, w)| is_ahletter(w))
            {
                iter.next();
                prev_pos_end = cur_pos + cur_len;
                prev_wb = cur_wb;
                continue;
            }
            if is_midletter_like(prev_wb) && is_ahletter(cur_wb) {
                iter.next();
                prev_pos_end = cur_pos + cur_len;
                prev_wb = cur_wb;
                continue;
            }
            // WB7a: Hebrew_Letter x Single_Quote
            if prev_wb == Wb::HebrewLetter && cur_wb == Wb::SingleQuote {
                iter.next();
                prev_pos_end = cur_pos + cur_len;
                prev_wb = cur_wb;
                continue;
            }
            // WB7b / WB7c: Hebrew_Letter x Double_Quote Hebrew_Letter
            if prev_wb == Wb::HebrewLetter
                && cur_wb == Wb::DoubleQuote
                && next_meaningful(rest, cur_pos + cur_len)
                    .is_some_and(|(_, _, w)| w == Wb::HebrewLetter)
            {
                iter.next();
                prev_pos_end = cur_pos + cur_len;
                prev_wb = cur_wb;
                continue;
            }
            if prev_wb == Wb::DoubleQuote && cur_wb == Wb::HebrewLetter {
                iter.next();
                prev_pos_end = cur_pos + cur_len;
                prev_wb = cur_wb;
                continue;
            }
            // WB8 / WB9 / WB10: Numeric x Numeric, AHLetter x Numeric, Numeric x AHLetter
            if (prev_wb == Wb::Numeric && cur_wb == Wb::Numeric)
                || (is_ahletter(prev_wb) && cur_wb == Wb::Numeric)
                || (prev_wb == Wb::Numeric && is_ahletter(cur_wb))
            {
                iter.next();
                prev_pos_end = cur_pos + cur_len;
                prev_wb = cur_wb;
                continue;
            }
            // WB11 / WB12: Numeric x (MidNum | MidNumLetQ) Numeric
            if prev_wb == Wb::Numeric
                && is_midnum_like(cur_wb)
                && next_meaningful(rest, cur_pos + cur_len)
                    .is_some_and(|(_, _, w)| w == Wb::Numeric)
            {
                iter.next();
                prev_pos_end = cur_pos + cur_len;
                prev_wb = cur_wb;
                continue;
            }
            if is_midnum_like(prev_wb) && cur_wb == Wb::Numeric {
                iter.next();
                prev_pos_end = cur_pos + cur_len;
                prev_wb = cur_wb;
                continue;
            }
            // WB13: Katakana x Katakana
            if prev_wb == Wb::Katakana && cur_wb == Wb::Katakana {
                iter.next();
                prev_pos_end = cur_pos + cur_len;
                prev_wb = cur_wb;
                continue;
            }
            // WB13a / WB13b: ExtendNumLet connectors
            if matches!(
                prev_wb,
                Wb::ALetter | Wb::HebrewLetter | Wb::Numeric | Wb::Katakana | Wb::ExtendNumLet
            ) && cur_wb == Wb::ExtendNumLet
            {
                iter.next();
                prev_pos_end = cur_pos + cur_len;
                prev_wb = cur_wb;
                continue;
            }
            if prev_wb == Wb::ExtendNumLet
                && matches!(
                    cur_wb,
                    Wb::ALetter | Wb::HebrewLetter | Wb::Numeric | Wb::Katakana
                )
            {
                iter.next();
                prev_pos_end = cur_pos + cur_len;
                prev_wb = cur_wb;
                continue;
            }
            // WB15 / WB16: RegionalIndicator pairs
            if prev_wb == Wb::RegionalIndicator && cur_wb == Wb::RegionalIndicator && ri_odd {
                iter.next();
                prev_pos_end = cur_pos + cur_len;
                ri_odd = false;
                continue;
            }
            break;
        }

        self.pos = start + prev_pos_end;
        Some(&self.s[start..start + prev_pos_end])
    }
}

impl FusedIterator for SplitWordBounds<'_> {}

pub struct SplitWordBoundIndices<'a> {
    inner: SplitWordBounds<'a>,
    base_ptr: usize,
}

impl<'a> Iterator for SplitWordBoundIndices<'a> {
    type Item = (usize, &'a str);

    fn next(&mut self) -> Option<Self::Item> {
        let w = self.inner.next()?;
        let off = (w.as_ptr() as usize) - self.base_ptr;
        Some((off, w))
    }
}

impl FusedIterator for SplitWordBoundIndices<'_> {}

pub trait UnicodeSegmentation {
    fn graphemes(&self, is_extended: bool) -> Graphemes<'_>;
    fn grapheme_indices(&self, is_extended: bool) -> GraphemeIndices<'_>;
    fn split_word_bounds(&self) -> SplitWordBounds<'_>;
    fn split_word_bound_indices(&self) -> SplitWordBoundIndices<'_>;
}

impl UnicodeSegmentation for str {
    fn graphemes(&self, is_extended: bool) -> Graphemes<'_> {
        graphemes(self, is_extended)
    }

    fn grapheme_indices(&self, is_extended: bool) -> GraphemeIndices<'_> {
        grapheme_indices(self, is_extended)
    }

    fn split_word_bounds(&self) -> SplitWordBounds<'_> {
        split_word_bounds(self)
    }

    fn split_word_bound_indices(&self) -> SplitWordBoundIndices<'_> {
        split_word_bound_indices(self)
    }
}

pub fn split_word_bounds(s: &str) -> SplitWordBounds<'_> {
    SplitWordBounds { s, pos: 0 }
}

pub fn split_word_bound_indices(s: &str) -> SplitWordBoundIndices<'_> {
    SplitWordBoundIndices {
        inner: split_word_bounds(s),
        base_ptr: s.as_ptr() as usize,
    }
}

pub fn graphemes(s: &str, is_extended: bool) -> Graphemes<'_> {
    Graphemes {
        s,
        pos: 0,
        extended: is_extended,
    }
}

pub fn grapheme_indices(s: &str, is_extended: bool) -> GraphemeIndices<'_> {
    GraphemeIndices {
        inner: graphemes(s, is_extended),
        base_ptr: s.as_ptr() as usize,
    }
}

pub fn grapheme_count(s: &str) -> usize {
    graphemes(s, true).count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clusters_ascii_crlf_combining_emoji_zwj_and_flags() {
        assert_eq!("a\r\nb".graphemes(true).collect::<Vec<_>>(), vec!["a", "\r\n", "b"]);
        // e + combining acute
        assert_eq!("e\u{0301}x".graphemes(true).collect::<Vec<_>>(), vec!["e\u{0301}", "x"]);
        // Family ZWJ emoji
        let fam = "👨\u{200D}👩\u{200D}👧";
        assert_eq!(fam.graphemes(true).collect::<Vec<_>>(), vec![fam]);
        // Two regional-indicator flags side by side
        let flags = "🇺🇸🇯🇵";
        assert_eq!(flags.graphemes(true).collect::<Vec<_>>(), vec!["🇺🇸", "🇯🇵"]);
        // Hangul Jamo L + V + T
        let hangul = "\u{1100}\u{1161}\u{11A8}";
        assert_eq!(hangul.graphemes(true).collect::<Vec<_>>(), vec![hangul]);
        // Indices
        assert_eq!(
            "a🇺🇸b".grapheme_indices(true).collect::<Vec<_>>(),
            vec![(0, "a"), (1, "🇺🇸"), (9, "b")]
        );
    }
}
