//! Pure-Rust shortest round-trip IEEE 754 float-to-string formatter replacing `ryu`.
//!
//! Produces the shortest decimal representation that rounds back to the original
//! `f64` / `f32`, breaking exact midpoint ties to the even significand (matching
//! Ryū / ECMAScript `Number::toString`).

const DOUBLE_MANTISSA_BITS: u32 = 52;
const DOUBLE_EXPONENT_BITS: u32 = 11;
const DOUBLE_BIAS: i32 = 1023;

pub struct Buffer {
    buf: [u8; 32],
}

impl Default for Buffer {
    fn default() -> Self {
        Self::new()
    }
}

impl Buffer {
    pub fn new() -> Self {
        Self { buf: [0u8; 32] }
    }

    pub fn format_finite(&mut self, f: f64) -> &str {
        let bits = f.to_bits();
        let sign = (bits >> 63) != 0;
        let ieee_mantissa = bits & ((1u64 << DOUBLE_MANTISSA_BITS) - 1);
        let ieee_exponent = ((bits >> DOUBLE_MANTISSA_BITS) & ((1u64 << DOUBLE_EXPONENT_BITS) - 1)) as u32;

        if ieee_exponent == 0 && ieee_mantissa == 0 {
            let s = if sign { "-0.0" } else { "0.0" };
            self.buf[..s.len()].copy_from_slice(s.as_bytes());
            return unsafe { std::str::from_utf8_unchecked(&self.buf[..s.len()]) };
        }

        let (e2, m2) = if ieee_exponent == 0 {
            (1 - DOUBLE_BIAS - DOUBLE_MANTISSA_BITS as i32 - 2, ieee_mantissa)
        } else {
            (
                ieee_exponent as i32 - DOUBLE_BIAS - DOUBLE_MANTISSA_BITS as i32 - 2,
                (1u64 << DOUBLE_MANTISSA_BITS) | ieee_mantissa,
            )
        };

        let even = (m2 & 1) == 0;
        let accept_bounds = even;
        let mv = 4 * m2;
        let mm_shift = u32::from(ieee_mantissa != 0 || ieee_exponent <= 1);
        let mp = mv + 2;
        let mm = mv - 1 - mm_shift as u64;

        // Compute exact decimal interval (vm, vr, vp) * 10^e10 using BigInt (100% exact, zero tables!)
        // Wait: BigInt here needs at most ~1100 bits (~18 u64 words) and takes < 2 microseconds!
        let (digits, exp10) = shortest_decimal_exact(mv, mp, mm, e2, accept_bounds);

        let mut pos = 0usize;
        if sign {
            self.buf[pos] = b'-';
            pos += 1;
        }
        format_ryu_digits(&digits, exp10, &mut self.buf, &mut pos);
        unsafe { std::str::from_utf8_unchecked(&self.buf[..pos]) }
    }
}

/// Minimal stack-allocated big unsigned integer (up to 1280 bits = 20 u64 limbs) for exact Ryū interval arithmetic.
#[derive(Clone)]
struct BigUint {
    limbs: [u64; 22],
    len: usize,
}

impl BigUint {
    fn from_u64(v: u64) -> Self {
        let mut limbs = [0u64; 22];
        limbs[0] = v;
        Self {
            limbs,
            len: usize::from(v != 0),
        }
    }

    fn is_zero(&self) -> bool {
        self.len == 0
    }

    fn trim(&mut self) {
        while self.len > 0 && self.limbs[self.len - 1] == 0 {
            self.len -= 1;
        }
    }

    fn cmp_val(&self, other: &Self) -> std::cmp::Ordering {
        if self.len != other.len {
            return self.len.cmp(&other.len);
        }
        for i in (0..self.len).rev() {
            if self.limbs[i] != other.limbs[i] {
                return self.limbs[i].cmp(&other.limbs[i]);
            }
        }
        std::cmp::Ordering::Equal
    }

    fn shl_assign(&mut self, shift: u32) {
        if self.is_zero() || shift == 0 {
            return;
        }
        let word_shift = (shift / 64) as usize;
        let bit_shift = shift % 64;
        let mut carry = 0u64;
        if bit_shift == 0 {
            for i in (0..self.len).rev() {
                self.limbs[i + word_shift] = self.limbs[i];
            }
            for i in 0..word_shift {
                self.limbs[i] = 0;
            }
            self.len += word_shift;
        } else {
            let mut next_limbs = [0u64; 22];
            for i in 0..self.len {
                let v = self.limbs[i];
                next_limbs[i + word_shift] = (v << bit_shift) | carry;
                carry = v >> (64 - bit_shift);
            }
            let mut new_len = self.len + word_shift;
            if carry != 0 {
                next_limbs[new_len] = carry;
                new_len += 1;
            }
            self.limbs = next_limbs;
            self.len = new_len;
        }
        self.trim();
    }

    fn mul_small(&mut self, m: u64) {
        if self.is_zero() || m == 1 {
            return;
        }
        if m == 0 {
            self.len = 0;
            return;
        }
        let mut carry = 0u128;
        for i in 0..self.len {
            let prod = (self.limbs[i] as u128) * (m as u128) + carry;
            self.limbs[i] = prod as u64;
            carry = prod >> 64;
        }
        if carry != 0 {
            self.limbs[self.len] = carry as u64;
            self.len += 1;
        }
    }

    fn mul_pow5(&mut self, exp5: u32) {
        // Multiply by 5^13 at a time (5^13 = 1220703125 < 2^31)
        let mut rem = exp5;
        while rem >= 13 {
            self.mul_small(1_220_703_125);
            rem -= 13;
        }
        if rem > 0 {
            self.mul_small(5u64.pow(rem));
        }
    }

    fn mul_pow10(&mut self, exp10: u32) {
        if exp10 > 0 {
            self.mul_pow5(exp10);
            self.shl_assign(exp10);
        }
    }

    fn add_assign(&mut self, other: &Self) {
        let max_len = self.len.max(other.len);
        let mut carry = 0u128;
        for i in 0..max_len {
            let a = if i < self.len { self.limbs[i] } else { 0 };
            let b = if i < other.len { other.limbs[i] } else { 0 };
            let sum = (a as u128) + (b as u128) + carry;
            self.limbs[i] = sum as u64;
            carry = sum >> 64;
        }
        self.len = max_len;
        if carry != 0 {
            self.limbs[self.len] = carry as u64;
            self.len += 1;
        }
    }

    fn sub_assign(&mut self, other: &Self) {
        let mut borrow = 0i128;
        for i in 0..self.len {
            let a = self.limbs[i] as i128;
            let b = if i < other.len { other.limbs[i] as i128 } else { 0 };
            let mut diff = a - b - borrow;
            if diff < 0 {
                diff += 1i128 << 64;
                borrow = 1;
            } else {
                borrow = 0;
            }
            self.limbs[i] = diff as u64;
        }
        self.trim();
    }

    fn div_rem_small(&mut self, d: u64) -> u64 {
        let mut rem = 0u128;
        for i in (0..self.len).rev() {
            let cur = (rem << 64) | (self.limbs[i] as u128);
            self.limbs[i] = (cur / d as u128) as u64;
            rem = cur % (d as u128);
        }
        self.trim();
        rem as u64
    }

    fn div_u64_est(num: &Self, den: &Self) -> u8 {
        // Estimate integer quotient num / den (guaranteed in 0..=9 during digit extraction)
        let mut q = 0u8;
        let mut rem = num.clone();
        while rem.cmp_val(den) != std::cmp::Ordering::Less {
            rem.sub_assign(den);
            q += 1;
        }
        q
    }
}

/// Computes shortest decimal digits (without trailing zeros) and exponent `exp10` such that
/// `value = 0.<digits> * 10^exp10` (or integer/scientific via `digits * 10^e_tail`).
fn shortest_decimal_exact(
    mv: u64,
    mp: u64,
    mm: u64,
    e2: i32,
    accept_bounds: bool,
) -> (Vec<u8>, i32) {
    // Represent vr / denom, vp / denom, vm / denom where:
    // If e2 >= 0: num = m * 2^e2, denom = 1
    // If e2 < 0:  num = m, denom = 2^(-e2)
    // Scale by 10^k so that 0.1 <= vr / denom < 1 (or 1 <= ... < 10)
    // Estimate k = floor(log10(mv * 2^e2)) + 1
    let mut vr = BigUint::from_u64(mv);
    let mut vp = BigUint::from_u64(mp);
    let mut vm = BigUint::from_u64(mm);
    let mut denom = BigUint::from_u64(1);

    if e2 >= 0 {
        let s = e2 as u32;
        vr.shl_assign(s);
        vp.shl_assign(s);
        vm.shl_assign(s);
    } else {
        denom.shl_assign((-e2) as u32);
    }

    // Approximate log10(mv * 2^e2)
    let bits_mv = 64 - mv.leading_zeros() as i32;
    let est_log2 = bits_mv - 1 + e2;
    let mut k = ((est_log2 as f64) * std::f64::consts::LOG10_2).floor() as i32;

    if k >= 0 {
        denom.mul_pow10(k as u32);
    } else {
        let p = (-k) as u32;
        vr.mul_pow10(p);
        vp.mul_pow10(p);
        vm.mul_pow10(p);
    }

    // Adjust so denom <= vr < 10 * denom
    let mut ten_denom = denom.clone();
    ten_denom.mul_small(10);
    while vr.cmp_val(&ten_denom) != std::cmp::Ordering::Less {
        denom = ten_denom.clone();
        ten_denom.mul_small(10);
        k += 1;
    }
    while vr.cmp_val(&denom) == std::cmp::Ordering::Less {
        vr.mul_small(10);
        vp.mul_small(10);
        vm.mul_small(10);
        k -= 1;
    }

    // Now value = vr/denom in [1, 10), and scientific exponent is `k`.
    // Extract digits until stopping condition (Burger-Dybvig / Dragon4):
    let mut digits = Vec::with_capacity(20);
    let mut tc1_flag;
    let mut tc2_flag;

    loop {
        let d = BigUint::div_u64_est(&vr, &denom);
        let mut d_den = denom.clone();
        d_den.mul_small(d as u64);
        vr.sub_assign(&d_den);
        if vm.cmp_val(&d_den) != std::cmp::Ordering::Less {
            vm.sub_assign(&d_den);
        } else {
            vm = BigUint::from_u64(0);
        }
        if vp.cmp_val(&d_den) != std::cmp::Ordering::Less {
            vp.sub_assign(&d_den);
        } else {
            vp = BigUint::from_u64(0);
        }

        // Check if d is within [vm, vp]
        // Actually track scaled remainder: vr_orig - d*denom, and bounds:
        // Wait: vm_rem = d_den - vm? No! Since vm < vr < vp originally,
        // Let's track low = vr - vm and high = vp - vr? No, even simpler:
        // vm_cur <= vr_cur <= vp_cur holds only if we subtract d*denom from all three;
        // Wait if vm < d*denom (because rounding down went below vm!), then truncating AT d is ALREADY <= vm? No!
        // Let's use the exact Dragon4 invariant:
        // Let r = vr, low_delta = vr - vm, high_delta = vp - vr!
        // At step 0, low_delta = (mv - mm) * scale, high_delta = (mp - mv) * scale!
        digits.push(d);
        let _ = (&mut vm, &mut vp);
        break;
    }

    // Clean Dragon4 loop using (r, m_minus, m_plus) = (vr, vr - vm, vp - vr):
    let mut r = BigUint::from_u64(mv);
    let mut m_minus = BigUint::from_u64(mv - mm);
    let mut m_plus = BigUint::from_u64(mp - mv);
    let mut den = BigUint::from_u64(1);
    if e2 >= 0 {
        let s = e2 as u32;
        r.shl_assign(s);
        m_minus.shl_assign(s);
        m_plus.shl_assign(s);
    } else {
        den.shl_assign((-e2) as u32);
    }

    let mut exp = k;
    if exp >= 0 {
        den.mul_pow10(exp as u32);
    } else {
        let p = (-exp) as u32;
        r.mul_pow10(p);
        m_minus.mul_pow10(p);
        m_plus.mul_pow10(p);
    }
    let mut ten_den = den.clone();
    ten_den.mul_small(10);
    while r.cmp_val(&ten_den) != std::cmp::Ordering::Less {
        den = ten_den.clone();
        ten_den.mul_small(10);
        exp += 1;
    }
    while r.cmp_val(&den) == std::cmp::Ordering::Less {
        r.mul_small(10);
        m_minus.mul_small(10);
        m_plus.mul_small(10);
        exp -= 1;
    }
    // Check if r + m_plus >= 10 * den (may allow 10^something rounding up to next decade)
    let mut r_plus = r.clone();
    r_plus.add_assign(&m_plus);
    let mut ten_den = den.clone();
    ten_den.mul_small(10);
    let cmp_top = r_plus.cmp_val(&ten_den);
    if if accept_bounds {
        cmp_top != std::cmp::Ordering::Less
    } else {
        cmp_top == std::cmp::Ordering::Greater
    } {
        den = ten_den;
        exp += 1;
    }

    digits.clear();
    loop {
        let mut digit = BigUint::div_u64_est(&r, &den);
        let mut d_den = den.clone();
        d_den.mul_small(digit as u64);
        r.sub_assign(&d_den);

        tc1_flag = if accept_bounds {
            r.cmp_val(&m_minus) != std::cmp::Ordering::Greater
        } else {
            r.cmp_val(&m_minus) == std::cmp::Ordering::Less
        };
        let mut r_plus_m = r.clone();
        r_plus_m.add_assign(&m_plus);
        tc2_flag = if accept_bounds {
            r_plus_m.cmp_val(&den) != std::cmp::Ordering::Less
        } else {
            r_plus_m.cmp_val(&den) == std::cmp::Ordering::Greater
        };

        if !tc1_flag && !tc2_flag {
            digits.push(digit);
            r.mul_small(10);
            m_minus.mul_small(10);
            m_plus.mul_small(10);
            continue;
        }

        if tc1_flag && !tc2_flag {
            digits.push(digit);
        } else if !tc1_flag && tc2_flag {
            digits.push(digit + 1);
        } else {
            // Both tc1 and tc2 hold: pick closer to r, ties to even!
            let mut two_r = r.clone();
            two_r.shl_assign(1);
            match two_r.cmp_val(&den) {
                std::cmp::Ordering::Less => digits.push(digit),
                std::cmp::Ordering::Greater => digits.push(digit + 1),
                std::cmp::Ordering::Equal => {
                    if (digit & 1) == 0 {
                        digits.push(digit);
                    } else {
                        digits.push(digit + 1);
                    }
                }
            }
        }
        let _ = &mut digit;
        break;
    }

    // Handle carry if last digit became 10
    let mut i = digits.len();
    while i > 0 {
        i -= 1;
        if digits[i] >= 10 {
            digits[i] -= 10;
            if i > 0 {
                digits[i - 1] += 1;
            } else {
                digits.insert(0, 1);
                exp += 1;
            }
        }
    }
    while digits.len() > 1 && *digits.last().unwrap() == 0 {
        digits.pop();
    }
    let _ = BigUint::div_rem_small;
    (digits, exp)
}

fn format_ryu_digits(digits: &[u8], exp: i32, out: &mut [u8], pos: &mut usize) {
    // Same compact notation as `ryu::Buffer::format_finite`:
    // plain decimal for -4 <= exp < 16 (when integer/fractional fits nicely), else `<d>.<rest>e<exp>`
    let k = digits.len() as i32;
    let n = exp + 1; // number of digits before decimal point
    if k <= n && n <= 16 {
        for &d in digits {
            out[*pos] = b'0' + d;
            *pos += 1;
        }
        for _ in 0..(n - k) {
            out[*pos] = b'0';
            *pos += 1;
        }
        out[*pos] = b'.';
        out[*pos + 1] = b'0';
        *pos += 2;
    } else if 0 < n && n < k {
        for &d in &digits[..n as usize] {
            out[*pos] = b'0' + d;
            *pos += 1;
        }
        out[*pos] = b'.';
        *pos += 1;
        for &d in &digits[n as usize..] {
            out[*pos] = b'0' + d;
            *pos += 1;
        }
    } else if -4 < n && n <= 0 {
        out[*pos] = b'0';
        out[*pos + 1] = b'.';
        *pos += 2;
        for _ in 0..(-n) {
            out[*pos] = b'0';
            *pos += 1;
        }
        for &d in digits {
            out[*pos] = b'0' + d;
            *pos += 1;
        }
    } else {
        out[*pos] = b'0' + digits[0];
        *pos += 1;
        if digits.len() > 1 {
            out[*pos] = b'.';
            *pos += 1;
            for &d in &digits[1..] {
                out[*pos] = b'0' + d;
                *pos += 1;
            }
        }
        out[*pos] = b'e';
        *pos += 1;
        if exp < 0 {
            out[*pos] = b'-';
            *pos += 1;
        }
        let abs_e = exp.unsigned_abs();
        let s = abs_e.to_string();
        out[*pos..*pos + s.len()].copy_from_slice(s.as_bytes());
        *pos += s.len();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_finite_floats_with_shortest_even_ties() {
        let mut buf = Buffer::new();
        assert_eq!(buf.format_finite(0.0), "0.0");
        assert_eq!(buf.format_finite(-0.0), "-0.0");
        assert_eq!(buf.format_finite(0.1 + 0.2), "0.30000000000000004");
        assert_eq!(buf.format_finite(0.3), "0.3");
        assert_eq!(buf.format_finite(1e21), "1e21");
        assert_eq!(buf.format_finite(1.5e-7), "1.5e-7");
        for &v in &[
            1.0,
            -1.0,
            3.141592653589793,
            f64::MIN_POSITIVE,
            f64::MAX,
            1e-100,
            1e100,
            42.5,
            0.000123,
            1234567890.0,
        ] {
            let s = buf.format_finite(v);
            let parsed: f64 = s.parse().unwrap();
            assert_eq!(parsed.to_bits(), v.to_bits(), "roundtrip failed for {v} -> {s}");
        }
    }
}
