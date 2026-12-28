/// Construct a [`crate::Value`] from JSON-like literal syntax (compatible with `serde_json::json!`).
#[macro_export]
macro_rules! json {
    (null) => {
        $crate::Value::Null
    };
    (true) => {
        $crate::Value::Bool(true)
    };
    (false) => {
        $crate::Value::Bool(false)
    };
    ([ $($tt:tt)* ]) => {{
        let mut __arr = ::std::vec::Vec::new();
        $crate::__json_array!(__arr; $($tt)*);
        $crate::Value::Array(__arr)
    }};
    ({ $($tt:tt)* }) => {{
        let mut __map = $crate::Map::new();
        $crate::__json_object!(__map; $($tt)*);
        $crate::Value::Object(__map)
    }};
    ($other:expr) => {
        $crate::to_value(&$other).expect("json! value serialization failed")
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __json_object {
    ($map:ident;) => {};
    ($map:ident; $key:tt : null $(, $($rest:tt)*)?) => {{
        $map.insert(::std::string::String::from($key), $crate::Value::Null);
        $( $crate::__json_object!($map; $($rest)*); )?
    }};
    ($map:ident; $key:tt : true $(, $($rest:tt)*)?) => {{
        $map.insert(::std::string::String::from($key), $crate::Value::Bool(true));
        $( $crate::__json_object!($map; $($rest)*); )?
    }};
    ($map:ident; $key:tt : false $(, $($rest:tt)*)?) => {{
        $map.insert(::std::string::String::from($key), $crate::Value::Bool(false));
        $( $crate::__json_object!($map; $($rest)*); )?
    }};
    ($map:ident; $key:tt : [ $($inner:tt)* ] $(, $($rest:tt)*)?) => {{
        $map.insert(::std::string::String::from($key), $crate::json!([ $($inner)* ]));
        $( $crate::__json_object!($map; $($rest)*); )?
    }};
    ($map:ident; $key:tt : { $($inner:tt)* } $(, $($rest:tt)*)?) => {{
        $map.insert(::std::string::String::from($key), $crate::json!({ $($inner)* }));
        $( $crate::__json_object!($map; $($rest)*); )?
    }};
    ($map:ident; $key:tt : $val:expr $(, $($rest:tt)*)?) => {{
        $map.insert(::std::string::String::from($key), $crate::to_value(&$val).expect("json! field serialization failed"));
        $( $crate::__json_object!($map; $($rest)*); )?
    }};
}

#[doc(hidden)]
#[macro_export]
macro_rules! __json_array {
    ($arr:ident;) => {};
    ($arr:ident; null $(, $($rest:tt)*)?) => {{
        $arr.push($crate::Value::Null);
        $( $crate::__json_array!($arr; $($rest)*); )?
    }};
    ($arr:ident; true $(, $($rest:tt)*)?) => {{
        $arr.push($crate::Value::Bool(true));
        $( $crate::__json_array!($arr; $($rest)*); )?
    }};
    ($arr:ident; false $(, $($rest:tt)*)?) => {{
        $arr.push($crate::Value::Bool(false));
        $( $crate::__json_array!($arr; $($rest)*); )?
    }};
    ($arr:ident; [ $($inner:tt)* ] $(, $($rest:tt)*)?) => {{
        $arr.push($crate::json!([ $($inner)* ]));
        $( $crate::__json_array!($arr; $($rest)*); )?
    }};
    ($arr:ident; { $($inner:tt)* } $(, $($rest:tt)*)?) => {{
        $arr.push($crate::json!({ $($inner)* }));
        $( $crate::__json_array!($arr; $($rest)*); )?
    }};
    ($arr:ident; $elem:expr $(, $($rest:tt)*)?) => {{
        $arr.push($crate::to_value(&$elem).expect("json! element serialization failed"));
        $( $crate::__json_array!($arr; $($rest)*); )?
    }};
}
