//! Lightweight contextual error type replacing `anyhow` using only `std`.

use std::error::Error as StdError;
use std::fmt::{self, Debug, Display};

pub type Result<T, E = Error> = std::result::Result<T, E>;

#[allow(non_snake_case)]
pub fn Ok<T>(value: T) -> Result<T> {
    std::result::Result::Ok(value)
}

pub struct Error {
    inner: Box<dyn StdError + Send + Sync + 'static>,
}

struct MessageError<M>(M);

impl<M: Display> Debug for MessageError<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        Display::fmt(&self.0, f)
    }
}

impl<M: Display> Display for MessageError<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        Display::fmt(&self.0, f)
    }
}

impl<M: Display> StdError for MessageError<M> {}

struct ContextError<C> {
    context: C,
    source: Box<dyn StdError + Send + Sync + 'static>,
}

impl<C: Display> Debug for ContextError<C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {:?}", self.context, self.source)
    }
}

impl<C: Display> Display for ContextError<C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        Display::fmt(&self.context, f)
    }
}

impl<C: Display> StdError for ContextError<C> {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        Some(&*self.source)
    }
}

impl Error {
    pub fn new<E>(error: E) -> Self
    where
        E: StdError + Send + Sync + 'static,
    {
        Self {
            inner: Box::new(error),
        }
    }

    pub fn msg<M>(message: M) -> Self
    where
        M: Display + Send + Sync + 'static,
    {
        Self {
            inner: Box::new(MessageError(message)),
        }
    }

    pub fn context<C>(self, context: C) -> Self
    where
        C: Display + Send + Sync + 'static,
    {
        Self {
            inner: Box::new(ContextError {
                context,
                source: self.inner,
            }),
        }
    }

    pub fn downcast_ref<E>(&self) -> Option<&E>
    where
        E: StdError + 'static,
    {
        self.chain().find_map(|cause| cause.downcast_ref::<E>())
    }

    pub fn is<E>(&self) -> bool
    where
        E: StdError + 'static,
    {
        self.downcast_ref::<E>().is_some()
    }

    pub fn chain(&self) -> Chain<'_> {
        Chain {
            next: Some(&*self.inner),
        }
    }

    pub fn root_cause(&self) -> &(dyn StdError + 'static) {
        let mut cur: &(dyn StdError + 'static) = &*self.inner;
        while let Some(src) = cur.source() {
            cur = src;
        }
        cur
    }
}

impl<E> From<E> for Error
where
    E: StdError + Send + Sync + 'static,
{
    fn from(error: E) -> Self {
        Self::new(error)
    }
}

impl From<Error> for Box<dyn StdError + Send + Sync + 'static> {
    fn from(error: Error) -> Self {
        error.inner
    }
}

impl From<Error> for Box<dyn StdError + 'static> {
    fn from(error: Error) -> Self {
        error.inner
    }
}

impl Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        Display::fmt(&self.inner, f)?;
        if f.alternate() {
            let mut source = self.inner.source();
            while let Some(cause) = source {
                write!(f, ": {cause}")?;
                source = cause.source();
            }
        }
        std::result::Result::Ok(())
    }
}

impl Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if f.alternate() {
            return write!(f, "{self:#}");
        }
        Display::fmt(&self.inner, f)?;
        if let Some(mut cause) = self.inner.source() {
            f.write_str("\n\nCaused by:")?;
            let mut idx = 0usize;
            loop {
                write!(f, "\n    {idx}: {cause}")?;
                match cause.source() {
                    Some(next) => {
                        cause = next;
                        idx += 1;
                    }
                    None => break,
                }
            }
        }
        std::result::Result::Ok(())
    }
}

pub struct Chain<'a> {
    next: Option<&'a (dyn StdError + 'static)>,
}

impl<'a> Iterator for Chain<'a> {
    type Item = &'a (dyn StdError + 'static);

    fn next(&mut self) -> Option<Self::Item> {
        let current = self.next?;
        self.next = current.source();
        Some(current)
    }
}

pub trait Context<T, E> {
    fn context<C>(self, context: C) -> Result<T>
    where
        C: Display + Send + Sync + 'static;

    fn with_context<C, F>(self, f: F) -> Result<T>
    where
        C: Display + Send + Sync + 'static,
        F: FnOnce() -> C;
}

impl<T, E> Context<T, E> for std::result::Result<T, E>
where
    E: Into<Error>,
{
    fn context<C>(self, context: C) -> Result<T>
    where
        C: Display + Send + Sync + 'static,
    {
        self.map_err(|err| err.into().context(context))
    }

    fn with_context<C, F>(self, f: F) -> Result<T>
    where
        C: Display + Send + Sync + 'static,
        F: FnOnce() -> C,
    {
        self.map_err(|err| err.into().context(f()))
    }
}

impl<T> Context<T, std::convert::Infallible> for Option<T> {
    fn context<C>(self, context: C) -> Result<T>
    where
        C: Display + Send + Sync + 'static,
    {
        self.ok_or_else(|| Error::msg(context))
    }

    fn with_context<C, F>(self, f: F) -> Result<T>
    where
        C: Display + Send + Sync + 'static,
        F: FnOnce() -> C,
    {
        self.ok_or_else(|| Error::msg(f()))
    }
}

#[doc(hidden)]
pub mod __private {
    use super::*;

    use std::ops::Deref;

    pub struct Wrap<T>(pub T);

    impl<T> Deref for Wrap<T> {
        type Target = T;
        #[inline]
        fn deref(&self) -> &Self::Target {
            &self.0
        }
    }

    pub struct BoxedKind;
    impl BoxedKind {
        #[inline]
        pub fn new(&self, error: Error) -> Error {
            error
        }
    }

    impl Wrap<Error> {
        #[inline]
        pub fn automater_err_kind(&self) -> BoxedKind {
            BoxedKind
        }
    }

    pub struct TraitKind;
    impl TraitKind {
        #[inline]
        pub fn new<E: StdError + Send + Sync + 'static>(&self, error: E) -> Error {
            Error::new(error)
        }
    }

    pub struct AdhocKind;
    impl AdhocKind {
        #[inline]
        pub fn new<M: Display>(&self, message: M) -> Error {
            Error::msg(message.to_string())
        }
    }

    pub trait KindTrait {
        #[inline]
        fn automater_err_kind(&self) -> TraitKind {
            TraitKind
        }
    }
    impl<E: StdError + Send + Sync + 'static> KindTrait for Wrap<E> {}

    pub trait KindAdhoc {
        #[inline]
        fn automater_err_kind(&self) -> AdhocKind {
            AdhocKind
        }
    }
    impl<M: Display> KindAdhoc for M {}

    #[inline]
    pub fn format_err(args: fmt::Arguments<'_>) -> Error {
        if let Some(s) = args.as_str() {
            Error::msg(s)
        } else {
            Error::msg(args.to_string())
        }
    }
}

#[macro_export]
macro_rules! anyhow {
    ($msg:literal $(,)?) => {
        $crate::err::__private::format_err(format_args!($msg))
    };
    ($err:expr $(,)?) => {{
        #[allow(unused_imports)]
        use $crate::err::__private::{KindAdhoc as _, KindTrait as _, Wrap};
        let wrapped = Wrap($err);
        let kind = wrapped.automater_err_kind();
        kind.new(wrapped.0)
    }};
    ($fmt:expr, $($arg:tt)*) => {
        $crate::err::__private::format_err(format_args!($fmt, $($arg)*))
    };
}

#[macro_export]
macro_rules! format_err {
    ($($tt:tt)*) => {
        $crate::anyhow!($($tt)*)
    };
}

#[macro_export]
macro_rules! bail {
    ($($tt:tt)*) => {
        return ::std::result::Result::Err($crate::anyhow!($($tt)*))
    };
}

#[macro_export]
macro_rules! ensure {
    ($cond:expr $(,)?) => {
        if !$cond {
            $crate::bail!(concat!("Condition failed: `", stringify!($cond), "`"));
        }
    };
    ($cond:expr, $($arg:tt)+) => {
        if !$cond {
            $crate::bail!($($arg)+);
        }
    };
}

pub use crate::{anyhow, bail, ensure, format_err};

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;

    #[derive(Debug, PartialEq)]
    struct CustomErr(&'static str);
    impl Display for CustomErr {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(self.0)
        }
    }
    impl StdError for CustomErr {}

    #[test]
    fn context_chain_alternate_display_and_downcast() {
        let res: std::result::Result<(), CustomErr> = Err(CustomErr("disk full"));
        let err = res
            .context("write cache")
            .with_context(|| "save session")
            .unwrap_err();

        assert_eq!(format!("{err}"), "save session");
        assert_eq!(format!("{err:#}"), "save session: write cache: disk full");
        assert_eq!(err.root_cause().to_string(), "disk full");
        assert_eq!(err.downcast_ref::<CustomErr>(), Some(&CustomErr("disk full")));
        assert!(err.is::<CustomErr>());
        assert!(err
            .chain()
            .any(|cause| cause.downcast_ref::<CustomErr>() == Some(&CustomErr("disk full"))));

        let direct = Error::new(CustomErr("boom"));
        assert_eq!(direct.downcast_ref::<CustomErr>(), Some(&CustomErr("boom")));
    }

    #[test]
    fn macros_cover_all_forms() {
        let e1 = anyhow!("plain");
        assert_eq!(e1.to_string(), "plain");

        let e2 = anyhow!("count {}", 42);
        assert_eq!(e2.to_string(), "count 42");

        let count = 7;
        let e2_inline = anyhow!("inline {count}");
        assert_eq!(e2_inline.to_string(), "inline 7");

        let io_err = io::Error::new(io::ErrorKind::NotFound, "missing");
        let e3 = anyhow!(io_err);
        assert!(e3.downcast_ref::<io::Error>().is_some());

        let e4 = anyhow!(e1);
        assert_eq!(e4.to_string(), "plain");

        let opt: Option<i32> = None;
        assert_eq!(opt.context("empty").unwrap_err().to_string(), "empty");

        fn check_bail(ok: bool) -> Result<()> {
            ensure!(ok, "not ok {}", 1);
            if !ok {
                bail!("unreachable");
            }
            Ok(())
        }
        assert_eq!(check_bail(false).unwrap_err().to_string(), "not ok 1");
        assert!(check_bail(true).is_ok());
    }
}
