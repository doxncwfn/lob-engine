#[cfg(all(feature = "native-io", feature = "wasm-parse"))]
use serde_json as _;

#[cfg(any(feature = "native-io", feature = "wasm-parse"))]
pub(crate) fn from_str<'a, T: serde::Deserialize<'a>>(s: &'a str) -> Result<T, String> {
    #[cfg(feature = "native-io")]
    {
        sonic_rs::from_str(s).map_err(|e| e.to_string())
    }
    #[cfg(all(not(feature = "native-io"), feature = "wasm-parse"))]
    {
        serde_json::from_str(s).map_err(|e| e.to_string())
    }
}
