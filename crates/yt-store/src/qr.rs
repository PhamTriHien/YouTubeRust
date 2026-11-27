const ECC_FORMAT_L: u16 = 0b01;
const FORMAT_MASK: u16 = 0x5412;

#[derive(Clone, Copy)]
struct VersionSpec {
    version: u8,
    size: usize,
    total_codewords: usize,
    data_codewords: usize,
    ec_per_block: usize,
    blocks: usize,
}

const SPECS_L: [VersionSpec; 6] = [
    VersionSpec {
        version: 1,
        size: 21,
        total_codewords: 26,
        data_codewords: 19,
        ec_per_block: 7,
        blocks: 1,
    },
    VersionSpec {
        version: 2,
        size: 25,
        total_codewords: 44,
        data_codewords: 34,
        ec_per_block: 10,
        blocks: 1,
    },
    VersionSpec {
        version: 3,
        size: 29,
        total_codewords: 70,
        data_codewords: 55,
        ec_per_block: 15,
        blocks: 1,
    },
    VersionSpec {
        version: 4,
        size: 33,
        total_codewords: 100,
        data_codewords: 80,
        ec_per_block: 20,
        blocks: 1,
    },
    VersionSpec {
        version: 5,
        size: 37,
        total_codewords: 134,
        data_codewords: 108,
        ec_per_block: 26,
        blocks: 1,
    },
    VersionSpec {
        version: 6,
        size: 41,
        total_codewords: 172,
        data_codewords: 136,
        ec_per_block: 18,
        blocks: 2,
    },
];

fn select_spec(byte_len: usize) -> Option<VersionSpec> {
    SPECS_L
        .iter()
        .copied()
        .find(|s| (s.data_codewords * 8).saturating_sub(12) / 8 >= byte_len)
}

struct Gf256 {
    exp: [u8; 512],
    log: [u8; 256],
}

impl Gf256 {
    const fn new() -> Self {
        let mut exp = [0u8; 512];
        let mut log = [0u8; 256];
        let mut val = 1u16;
        let mut i = 0usize;
        while i < 255 {
            exp[i] = val as u8;
            exp[i + 255] = val as u8;
            log[val as usize] = i as u8;
            val <<= 1;
            if (val & 0x100) != 0 {
                val ^= 0x11d;
            }
            i += 1;
        }
        Self { exp, log }
    }

    fn mul(&self, a: u8, b: u8) -> u8 {
        if a == 0 || b == 0 {
            0
        } else {
            self.exp[self.log[a as usize] as usize + self.log[b as usize] as usize]
        }
    }

    fn generator(&self, degree: usize) -> Vec<u8> {
        let mut poly = vec![1u8];
        for i in 0..degree {
            let factor = self.exp[i];
            let mut next = vec![0u8; poly.len() + 1];
            for (j, &coef) in poly.iter().enumerate() {
                next[j] ^= coef;
                next[j + 1] ^= self.mul(coef, factor);
            }
            poly = next;
        }
        poly
    }

    fn remainder(&self, data: &[u8], ec_len: usize) -> Vec<u8> {
        let gen_poly = self.generator(ec_len);
        let mut rem = vec![0u8; ec_len];
        for &byte in data {
            let factor = byte ^ rem[0];
            rem.copy_within(1.., 0);
            rem[ec_len - 1] = 0;
            for (slot, &g) in rem.iter_mut().zip(gen_poly[1..].iter()) {
                *slot ^= self.mul(g, factor);
            }
        }
        rem
    }
}

const GF: Gf256 = Gf256::new();

fn encode_data_codewords(bytes: &[u8], data_codewords: usize) -> Vec<u8> {
    let mut bits = Vec::with_capacity(data_codewords * 8);
    let push_bits = |buf: &mut Vec<u8>, val: u32, count: usize| {
        for shift in (0..count).rev() {
            buf.push(((val >> shift) & 1) as u8);
        }
    };

    push_bits(&mut bits, 0b0100, 4);
    push_bits(&mut bits, bytes.len() as u32, 8);
    for &b in bytes {
        push_bits(&mut bits, u32::from(b), 8);
    }

    let target_bits = data_codewords * 8;
    let term_bits = (target_bits - bits.len()).min(4);
    bits.resize(bits.len() + term_bits, 0);
    while bits.len() % 8 != 0 {
        bits.push(0);
    }

    let mut out = Vec::with_capacity(data_codewords);
    for chunk in bits.as_chunks::<8>().0 {
        let mut byte = 0u8;
        for &bit in chunk {
            byte = (byte << 1) | bit;
        }
        out.push(byte);
    }

    let pad_bytes = [0xec, 0x11];
    let mut pad_idx = 0usize;
    while out.len() < data_codewords {
        out.push(pad_bytes[pad_idx & 1]);
        pad_idx += 1;
    }
    out
}

fn interleave_codewords(data: &[u8], spec: VersionSpec) -> Vec<u8> {
    let block_data_len = spec.data_codewords / spec.blocks;
    let mut data_blocks = Vec::with_capacity(spec.blocks);
    let mut ecc_blocks = Vec::with_capacity(spec.blocks);
    for b in 0..spec.blocks {
        let start = b * block_data_len;
        let slice = &data[start..start + block_data_len];
        data_blocks.push(slice);
        ecc_blocks.push(GF.remainder(slice, spec.ec_per_block));
    }

    let mut out = Vec::with_capacity(spec.total_codewords);
    for i in 0..block_data_len {
        for block in &data_blocks {
            out.push(block[i]);
        }
    }
    for i in 0..spec.ec_per_block {
        for ecc in &ecc_blocks {
            out.push(ecc[i]);
        }
    }
    out
}

struct QrMatrix {
    size: usize,
    modules: Vec<bool>,
    is_function: Vec<bool>,
}

impl QrMatrix {
    fn new(size: usize) -> Self {
        let len = size * size;
        Self {
            size,
            modules: vec![false; len],
            is_function: vec![false; len],
        }
    }

    fn get(&self, row: usize, col: usize) -> bool {
        self.modules[row * self.size + col]
    }

    fn set_function(&mut self, row: usize, col: usize, dark: bool) {
        let idx = row * self.size + col;
        self.modules[idx] = dark;
        self.is_function[idx] = true;
    }

    fn draw_finder(&mut self, top: usize, left: usize) {
        for dy in -1isize..=7 {
            for dx in -1isize..=7 {
                let r = top as isize + dy;
                let c = left as isize + dx;
                if r < 0 || c < 0 || r >= self.size as isize || c >= self.size as isize {
                    continue;
                }
                let dist = dy.abs_diff(3).max(dx.abs_diff(3));
                let dark = dist == 3 || dist <= 1;
                self.set_function(r as usize, c as usize, dark);
            }
        }
    }

    fn draw_alignment(&mut self, center_row: usize, center_col: usize) {
        for dy in -2isize..=2 {
            for dx in -2isize..=2 {
                let dist = dy.unsigned_abs().max(dx.unsigned_abs());
                let dark = dist == 2 || dist == 0;
                self.set_function(
                    (center_row as isize + dy) as usize,
                    (center_col as isize + dx) as usize,
                    dark,
                );
            }
        }
    }

    fn draw_function_patterns(&mut self, spec: VersionSpec) {
        let s = self.size;
        self.draw_finder(0, 0);
        self.draw_finder(0, s - 7);
        self.draw_finder(s - 7, 0);

        for i in 8..s - 8 {
            let dark = i % 2 == 0;
            self.set_function(6, i, dark);
            self.set_function(i, 6, dark);
        }

        if spec.version >= 2 {
            let pos = s - 7;
            self.draw_alignment(pos, pos);
        }

        self.set_function(4 * spec.version as usize + 9, 8, true);

        for i in 0..9 {
            if i != 6 {
                self.set_function(8, i, false);
                self.set_function(i, 8, false);
            }
        }
        for i in s - 8..s {
            self.set_function(8, i, false);
        }
        for i in s - 7..s {
            self.set_function(i, 8, false);
        }
    }

    fn draw_codewords(&mut self, codewords: &[u8]) {
        let s = self.size;
        let total_bits = codewords.len() * 8;
        let mut bit_idx = 0usize;
        let mut upward = true;
        let mut right = s as isize - 1;

        while right >= 1 {
            if right == 6 {
                right = 5;
            }
            for step in 0..s {
                let row = if upward { s - 1 - step } else { step };
                for dx in 0..2 {
                    let col = (right - dx) as usize;
                    let idx = row * s + col;
                    if !self.is_function[idx] {
                        let dark = if bit_idx < total_bits {
                            let byte = codewords[bit_idx >> 3];
                            ((byte >> (7 - (bit_idx & 7))) & 1) != 0
                        } else {
                            false
                        };
                        self.modules[idx] = dark;
                        bit_idx += 1;
                    }
                }
            }
            upward = !upward;
            right -= 2;
        }
    }

    fn apply_mask(&mut self, mask: u8) {
        let s = self.size;
        for row in 0..s {
            for col in 0..s {
                let idx = row * s + col;
                if self.is_function[idx] {
                    continue;
                }
                let invert = match mask {
                    0 => (row + col) % 2 == 0,
                    1 => row % 2 == 0,
                    2 => col % 3 == 0,
                    3 => (row + col) % 3 == 0,
                    4 => (row / 2 + col / 3) % 2 == 0,
                    5 => (row * col) % 2 + (row * col) % 3 == 0,
                    6 => ((row * col) % 2 + (row * col) % 3) % 2 == 0,
                    7 => ((row + col) % 2 + (row * col) % 3) % 2 == 0,
                    _ => false,
                };
                if invert {
                    self.modules[idx] = !self.modules[idx];
                }
            }
        }
    }

    fn draw_format_bits(&mut self, mask: u8) {
        let data = (ECC_FORMAT_L << 3) | u16::from(mask & 7);
        let mut v = data << 10;
        for bit_pos in (10..=14).rev() {
            if ((v >> bit_pos) & 1) != 0 {
                v ^= 0x537 << (bit_pos - 10);
            }
        }
        let bits = ((data << 10) | (v & 0x3ff)) ^ FORMAT_MASK;
        let bit = |pos: usize| ((bits >> pos) & 1) != 0;
        let s = self.size;

        // MSB (bit 14) -> LSB (bit 0) around top-left finder
        let top_left = [
            (8, 0),
            (8, 1),
            (8, 2),
            (8, 3),
            (8, 4),
            (8, 5),
            (8, 7),
            (8, 8),
            (7, 8),
            (5, 8),
            (4, 8),
            (3, 8),
            (2, 8),
            (1, 8),
            (0, 8),
        ];
        for (i, &(r, c)) in top_left.iter().enumerate() {
            self.set_function(r, c, bit(14 - i));
        }

        // Second copy split across bottom-left (bits 14..=8) and top-right (bits 7..=0)
        for i in 0..7 {
            self.set_function(s - 1 - i, 8, bit(14 - i));
        }
        for i in 0..8 {
            self.set_function(8, s - 8 + i, bit(7 - i));
        }
    }

    fn penalty_score(&self) -> u32 {
        let s = self.size;
        let mut score = 0u32;

        // N1: runs of 5+ same-color modules in rows and columns
        for r in 0..s {
            let mut run_color = self.get(r, 0);
            let mut run_len = 1u32;
            for c in 1..s {
                let color = self.get(r, c);
                if color == run_color {
                    run_len += 1;
                } else {
                    if run_len >= 5 {
                        score += 3 + (run_len - 5);
                    }
                    run_color = color;
                    run_len = 1;
                }
            }
            if run_len >= 5 {
                score += 3 + (run_len - 5);
            }
        }
        for c in 0..s {
            let mut run_color = self.get(0, c);
            let mut run_len = 1u32;
            for r in 1..s {
                let color = self.get(r, c);
                if color == run_color {
                    run_len += 1;
                } else {
                    if run_len >= 5 {
                        score += 3 + (run_len - 5);
                    }
                    run_color = color;
                    run_len = 1;
                }
            }
            if run_len >= 5 {
                score += 3 + (run_len - 5);
            }
        }

        // N2: 2x2 blocks of identical color
        for r in 0..s - 1 {
            for c in 0..s - 1 {
                let color = self.get(r, c);
                if self.get(r, c + 1) == color
                    && self.get(r + 1, c) == color
                    && self.get(r + 1, c + 1) == color
                {
                    score += 3;
                }
            }
        }

        // N3: 1:1:3:1:1 finder-like ratios with 4 light modules on either side
        let has_finder_seq = |get_at: &dyn Fn(usize) -> bool| -> u32 {
            const PAT_A: [bool; 11] = [
                true, false, true, true, true, false, true, false, false, false, false,
            ];
            const PAT_B: [bool; 11] = [
                false, false, false, false, true, false, true, true, true, false, true,
            ];
            let mut hits = 0u32;
            for start in 0..=s.saturating_sub(11) {
                let mut match_a = true;
                let mut match_b = true;
                for offset in 0..11 {
                    let v = get_at(start + offset);
                    if v != PAT_A[offset] {
                        match_a = false;
                    }
                    if v != PAT_B[offset] {
                        match_b = false;
                    }
                }
                if match_a {
                    hits += 40;
                }
                if match_b {
                    hits += 40;
                }
            }
            hits
        };
        for r in 0..s {
            score += has_finder_seq(&|c| self.get(r, c));
        }
        for c in 0..s {
            score += has_finder_seq(&|r| self.get(r, c));
        }

        // N4: dark module balance relative to 50%
        let dark = self.modules.iter().filter(|&&m| m).count() as i64;
        let total = (s * s) as i64;
        let diff = (dark * 2 - total).abs() * 10;
        let k = if diff == 0 {
            0
        } else {
            (diff + total - 1) / total - 1
        };
        score + (k as u32) * 10
    }
}

fn encode_matrix(bytes: &[u8]) -> Option<(VersionSpec, QrMatrix)> {
    let spec = select_spec(bytes.len())?;
    let data = encode_data_codewords(bytes, spec.data_codewords);
    let interleaved = interleave_codewords(&data, spec);

    let mut base = QrMatrix::new(spec.size);
    base.draw_function_patterns(spec);
    base.draw_codewords(&interleaved);

    let mut best_mask = 0u8;
    let mut best_score = u32::MAX;
    for mask in 0..8u8 {
        let mut candidate = QrMatrix {
            size: base.size,
            modules: base.modules.clone(),
            is_function: base.is_function.clone(),
        };
        candidate.apply_mask(mask);
        candidate.draw_format_bits(mask);
        let score = candidate.penalty_score();
        if score < best_score {
            best_score = score;
            best_mask = mask;
        }
    }

    base.apply_mask(best_mask);
    base.draw_format_bits(best_mask);
    Some((spec, base))
}

pub fn render_svg(data: &str) -> Option<String> {
    use std::fmt::Write as _;

    let (_spec, matrix) = encode_matrix(data.as_bytes())?;
    let quiet = 4usize;
    let dim = matrix.size + quiet * 2;

    let mut path = String::new();
    for r in 0..matrix.size {
        let y = r + quiet;
        let mut c = 0usize;
        while c < matrix.size {
            if !matrix.get(r, c) {
                c += 1;
                continue;
            }
            let start = c;
            while c < matrix.size && matrix.get(r, c) {
                c += 1;
            }
            let w = c - start;
            let _ = write!(path, "M{},{y}h{w}v1h-{w}z", start + quiet);
        }
    }

    Some(format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {dim} {dim}\" shape-rendering=\"crispEdges\"><rect width=\"{dim}\" height=\"{dim}\" fill=\"#ffffff\"/><path fill=\"#000000\" d=\"{path}\"/></svg>"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_expected_versions_and_enforces_capacity() {
        assert_eq!(select_spec(0).map(|s| s.version), Some(1));
        assert_eq!(select_spec(17).map(|s| s.version), Some(1));
        assert_eq!(select_spec(18).map(|s| s.version), Some(2));
        assert_eq!(select_spec(32).map(|s| s.version), Some(2));
        assert_eq!(select_spec(53).map(|s| s.version), Some(3));
        assert_eq!(select_spec(78).map(|s| s.version), Some(4));
        assert_eq!(select_spec(106).map(|s| s.version), Some(5));
        assert_eq!(select_spec(134).map(|s| s.version), Some(6));
        assert!(select_spec(135).is_none());
        assert!(render_svg(&"x".repeat(135)).is_none());
    }

    #[test]
    fn matrix_dimensions_and_function_patterns_are_valid() {
        let uri = "yt-sync://192.168.1.50:54321/123456";
        let (spec, mat) = encode_matrix(uri.as_bytes()).unwrap();
        assert_eq!(spec.version, 3);
        assert_eq!(mat.size, 29);

        // Top-left finder corners and center must be dark
        assert!(mat.get(0, 0));
        assert!(mat.get(0, 6));
        assert!(mat.get(6, 0));
        assert!(mat.get(3, 3));
        assert!(!mat.get(1, 1));
        // Dark module
        assert!(mat.get(4 * spec.version as usize + 9, 8));
        // Alignment pattern center for V3 at (22, 22)
        assert!(mat.get(22, 22));
        assert!(!mat.get(21, 21));
        assert!(mat.get(20, 20));
    }

    #[test]
    fn renders_balanced_svg_for_sync_uri_and_max_payload() {
        let uri = "yt-sync://192.168.1.50:54321/123456";
        let svg = render_svg(uri).expect("should render V3 QR");
        assert!(svg.starts_with("<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 37 37\""));
        assert!(svg.contains("shape-rendering=\"crispEdges\""));
        assert!(svg.ends_with("</svg>"));
        assert!(svg.len() > 200 && svg.len() < 16_384);

        let max_uri = "yt-sync://192.168.100.255:65535/123456";
        let max_svg = render_svg(max_uri).expect("should render V3 QR");
        assert!(max_svg.ends_with("</svg>"));

        let v6_payload = "a".repeat(134);
        let v6_svg = render_svg(&v6_payload).expect("should render V6 max byte capacity");
        assert!(v6_svg.contains("viewBox=\"0 0 49 49\""));
        assert!(v6_svg.ends_with("</svg>"));
    }
}
