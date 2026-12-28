//! Volatile memory wiping primitives replacing `zeroize`.

use core::ops::{Deref, DerefMut};
use core::ptr::write_volatile;
use core::sync::atomic::{compiler_fence, Ordering};

/// Trait for securely wiping sensitive data from memory via volatile writes + compiler fence.
pub trait Zeroize {
    fn zeroize(&mut self);
}

/// Marker trait indicating a type zeroizes its contents on `Drop`.
pub trait ZeroizeOnDrop {}

#[inline]
fn volatile_zero<T: Copy>(dst: &mut T, zero: T) {
    // SAFETY: `dst` is a valid, aligned, exclusive reference.
    unsafe { write_volatile(dst as *mut T, zero) };
    compiler_fence(Ordering::SeqCst);
}

macro_rules! impl_zeroize_prim {
    ($zero:expr; $($t:ty),*) => {
        $(
            impl Zeroize for $t {
                #[inline]
                fn zeroize(&mut self) {
                    volatile_zero(self, $zero);
                }
            }
        )*
    };
}

impl_zeroize_prim!(0; u8, u16, u32, u64, u128, usize, i8, i16, i32, i64, i128, isize);
impl_zeroize_prim!(false; bool);
impl_zeroize_prim!('\0'; char);

impl<T: Zeroize, const N: usize> Zeroize for [T; N] {
    fn zeroize(&mut self) {
        for item in self.iter_mut() {
            item.zeroize();
        }
        compiler_fence(Ordering::SeqCst);
    }
}

impl<T: Zeroize> Zeroize for [T] {
    fn zeroize(&mut self) {
        for item in self.iter_mut() {
            item.zeroize();
        }
        compiler_fence(Ordering::SeqCst);
    }
}

impl<T: Zeroize> Zeroize for Vec<T> {
    fn zeroize(&mut self) {
        for item in self.iter_mut() {
            item.zeroize();
        }
        let cap_bytes = self.capacity().saturating_mul(core::mem::size_of::<T>());
        self.clear();
        if cap_bytes > 0 {
            let ptr = self.as_mut_ptr() as *mut u8;
            // SAFETY: Clearing moved/dropped active items and zeroing the raw allocation
            // bytes across 0..capacity() * size_of::<T>() wipes all spare capacity without
            // dereferencing uninitialized `T`.
            unsafe {
                for i in 0..cap_bytes {
                    write_volatile(ptr.add(i), 0u8);
                }
            }
        }
        compiler_fence(Ordering::SeqCst);
    }
}

impl Zeroize for String {
    fn zeroize(&mut self) {
        // SAFETY: We wipe every byte (including spare capacity) to 0x00 and set len = 0,
        // which is always valid UTF-8.
        unsafe {
            let v = self.as_mut_vec();
            let cap = v.capacity();
            let ptr = v.as_mut_ptr();
            for i in 0..cap {
                write_volatile(ptr.add(i), 0u8);
            }
            v.set_len(0);
        }
        compiler_fence(Ordering::SeqCst);
    }
}

impl<T: Zeroize> Zeroize for Option<T> {
    fn zeroize(&mut self) {
        if let Some(val) = self.as_mut() {
            val.zeroize();
        }
        *self = None;
        compiler_fence(Ordering::SeqCst);
    }
}

impl<T: Zeroize + ?Sized> Zeroize for Box<T> {
    fn zeroize(&mut self) {
        (**self).zeroize();
    }
}

/// Wrapper that automatically calls [`Zeroize::zeroize`] when dropped.
#[derive(Clone, Default, Eq, PartialEq, PartialOrd, Ord)]
pub struct Zeroizing<Z: Zeroize>(Z);

impl<Z: Zeroize> Zeroizing<Z> {
    pub fn new(value: Z) -> Self {
        Self(value)
    }
}

impl<Z: Zeroize> Deref for Zeroizing<Z> {
    type Target = Z;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<Z: Zeroize> DerefMut for Zeroizing<Z> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl<Z: Zeroize> AsRef<Z> for Zeroizing<Z> {
    fn as_ref(&self) -> &Z {
        &self.0
    }
}

impl<Z: Zeroize> AsMut<Z> for Zeroizing<Z> {
    fn as_mut(&mut self) -> &mut Z {
        &mut self.0
    }
}

impl<Z: Zeroize> From<Z> for Zeroizing<Z> {
    fn from(value: Z) -> Self {
        Self(value)
    }
}

impl<Z: Zeroize + core::fmt::Debug> core::fmt::Debug for Zeroizing<Z> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        self.0.fmt(f)
    }
}

impl<Z: Zeroize> Zeroize for Zeroizing<Z> {
    fn zeroize(&mut self) {
        self.0.zeroize();
    }
}

impl<Z: Zeroize> ZeroizeOnDrop for Zeroizing<Z> {}

impl<Z: Zeroize> Drop for Zeroizing<Z> {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zeroizes_arrays_strings_and_zeroizing_wrapper() {
        let mut arr = [0xAAu8; 32];
        arr.zeroize();
        assert_eq!(arr, [0u8; 32]);

        let mut s = String::from("super-secret-token");
        let ptr = s.as_ptr();
        let old_len = s.len();
        s.zeroize();
        assert!(s.is_empty());
        // Verify wiped bytes remain zeroed while capacity stays allocated
        for i in 0..old_len {
            assert_eq!(unsafe { std::ptr::read_volatile(ptr.add(i)) }, 0);
        }

        let mut z = Zeroizing::new([42u8; 16]);
        assert_eq!(z[0], 42);
        z.zeroize();
        assert_eq!(*z, [0u8; 16]);

        // Verify Vec spare capacity (past len()) is wiped too
        let mut v = Vec::with_capacity(32);
        v.extend_from_slice(b"secret-payload-beyond-truncated-len");
        let vptr = v.as_ptr();
        let vcap = v.capacity();
        v.truncate(6);
        v.zeroize();
        assert!(v.is_empty());
        for i in 0..vcap {
            assert_eq!(unsafe { std::ptr::read_volatile(vptr.add(i)) }, 0);
        }
    }
}
