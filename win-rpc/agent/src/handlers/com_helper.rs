//! COM IDispatch helper for late-binding automation (Windows only).
//!
//! Wraps IDispatch with ergonomic methods for property access and method calls.
//! Used by WUA handlers which rely on IDispatch-based COM interfaces.

#[cfg(windows)]
pub mod imp {
    use anyhow::{anyhow, Context, Result};
    use std::mem::ManuallyDrop;
    use windows::core::{Interface, BSTR, GUID, PCWSTR};
    use windows::Win32::Foundation::VARIANT_BOOL;
    use windows::Win32::System::Com::*;
    use windows::Win32::System::Variant::*;

    fn to_wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Initialize COM for the current thread (MTA).
    pub fn com_init() -> Result<()> {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED)
                .ok()
                .context("CoInitializeEx failed")?;
        }
        Ok(())
    }

    /// RAII wrapper around IDispatch for late-binding COM automation.
    pub struct DispatchObject {
        disp: IDispatch,
    }

    impl DispatchObject {
        /// Create a COM object by ProgID (e.g. "Microsoft.Update.Session").
        pub fn create(prog_id: &str) -> Result<Self> {
            unsafe {
                let wide = to_wide(prog_id);
                let mut clsid = GUID::zeroed();
                CLSIDFromProgID(PCWSTR(wide.as_ptr()), &mut clsid)
                    .context("CLSIDFromProgID")?;
                let disp: IDispatch = CoCreateInstance(&clsid, None, CLSCTX_ALL)
                    .context("CoCreateInstance")?;
                Ok(Self { disp })
            }
        }

        /// Wrap an existing IDispatch.
        pub fn from_dispatch(disp: IDispatch) -> Self {
            Self { disp }
        }

        /// Wrap a VARIANT that contains VT_DISPATCH.
        pub fn from_variant(v: &VARIANT) -> Result<Self> {
            let disp = extract_dispatch(v)?;
            Ok(Self::from_dispatch(disp))
        }

        fn dispid(&self, name: &str) -> Result<i32> {
            unsafe {
                let wide = to_wide(name);
                let names = [PCWSTR(wide.as_ptr())];
                let mut dispid: i32 = 0;
                self.disp
                    .GetIDsOfNames(&GUID::zeroed(), names.as_ptr(), 1, 0, &mut dispid)
                    .with_context(|| format!("GetIDsOfNames('{name}')"))?;
                Ok(dispid)
            }
        }

        /// Get a property value by name.
        pub fn get(&self, name: &str) -> Result<VARIANT> {
            let dispid = self.dispid(name)?;
            unsafe {
                let mut result = VARIANT::default();
                let params = DISPPARAMS::default();
                self.disp
                    .Invoke(
                        dispid,
                        &GUID::zeroed(),
                        0,
                        DISPATCH_PROPERTYGET,
                        &params,
                        Some(&mut result),
                        None,
                        None,
                    )
                    .with_context(|| format!("PROPERTYGET '{name}'"))?;
                Ok(result)
            }
        }

        /// Put a property value by name.
        pub fn put(&self, name: &str, value: VARIANT) -> Result<()> {
            let dispid = self.dispid(name)?;
            unsafe {
                // DISPATCH_PROPERTYPUT requires DISPID_PROPERTYPUT (-3) in named args.
                let mut args = [value];
                let mut named = [DISPID_PROPERTYPUT];
                let params = DISPPARAMS {
                    rgvarg: args.as_mut_ptr(),
                    rgdispidNamedArgs: named.as_mut_ptr(),
                    cArgs: 1,
                    cNamedArgs: 1,
                };
                self.disp
                    .Invoke(
                        dispid,
                        &GUID::zeroed(),
                        0,
                        DISPATCH_PROPERTYPUT,
                        &params,
                        None,
                        None,
                        None,
                    )
                    .with_context(|| format!("PROPERTYPUT '{name}'"))?;
                Ok(())
            }
        }

        /// Call a method with no arguments.
        pub fn call0(&self, name: &str) -> Result<VARIANT> {
            let dispid = self.dispid(name)?;
            unsafe {
                let mut result = VARIANT::default();
                let params = DISPPARAMS::default();
                self.disp
                    .Invoke(
                        dispid,
                        &GUID::zeroed(),
                        0,
                        DISPATCH_METHOD,
                        &params,
                        Some(&mut result),
                        None,
                        None,
                    )
                    .with_context(|| format!("CALL0 '{name}'"))?;
                Ok(result)
            }
        }

        /// Call a method with one argument.
        pub fn call1(&self, name: &str, arg: VARIANT) -> Result<VARIANT> {
            let dispid = self.dispid(name)?;
            unsafe {
                // COM passes arguments in reverse order.
                let mut args = [arg];
                let params = DISPPARAMS {
                    rgvarg: args.as_mut_ptr(),
                    rgdispidNamedArgs: std::ptr::null_mut(),
                    cArgs: 1,
                    cNamedArgs: 0,
                };
                let mut result = VARIANT::default();
                self.disp
                    .Invoke(
                        dispid,
                        &GUID::zeroed(),
                        0,
                        DISPATCH_METHOD,
                        &params,
                        Some(&mut result),
                        None,
                        None,
                    )
                    .with_context(|| format!("CALL1 '{name}'"))?;
                Ok(result)
            }
        }

        /// Get the Count property as i32 (common on COM collections).
        pub fn count(&self) -> Result<i32> {
            extract_i32(&self.get("Count")?)
        }

        /// Call Item(index) — common on COM collections.
        pub fn item(&self, index: i32) -> Result<DispatchObject> {
            let v = self.call1("Item", var_i32(index))?;
            Self::from_variant(&v)
        }

        /// Get a ref to the inner IDispatch (for passing as VARIANT to put()).
        pub fn as_variant(&self) -> VARIANT {
            var_dispatch(&self.disp)
        }
    }

    // ---- VARIANT creation helpers ----

    pub fn var_bstr(s: &str) -> VARIANT {
        unsafe {
            let mut v = VARIANT::default();
            v.Anonymous.Anonymous.vt = VT_BSTR;
            v.Anonymous.Anonymous.Anonymous.bstrVal = ManuallyDrop::new(BSTR::from(s));
            v
        }
    }

    pub fn var_i32(val: i32) -> VARIANT {
        unsafe {
            let mut v = VARIANT::default();
            v.Anonymous.Anonymous.vt = VT_I4;
            v.Anonymous.Anonymous.Anonymous.lVal = val;
            v
        }
    }

    pub fn var_bool(val: bool) -> VARIANT {
        unsafe {
            let mut v = VARIANT::default();
            v.Anonymous.Anonymous.vt = VT_BOOL;
            v.Anonymous.Anonymous.Anonymous.boolVal = VARIANT_BOOL(if val { -1 } else { 0 });
            v
        }
    }

    pub fn var_dispatch(disp: &IDispatch) -> VARIANT {
        unsafe {
            let mut v = VARIANT::default();
            v.Anonymous.Anonymous.vt = VT_DISPATCH;
            v.Anonymous.Anonymous.Anonymous.pdispVal =
                ManuallyDrop::new(Some(disp.clone()));
            v
        }
    }

    // ---- VARIANT extraction helpers ----

    pub fn extract_dispatch(v: &VARIANT) -> Result<IDispatch> {
        unsafe {
            let inner = &v.Anonymous.Anonymous;
            if inner.vt == VT_DISPATCH {
                inner
                    .Anonymous
                    .pdispVal
                    .as_ref()
                    .cloned()
                    .ok_or_else(|| anyhow!("NULL IDispatch in VARIANT"))
            } else {
                Err(anyhow!("Expected VT_DISPATCH, got vt={}", inner.vt.0))
            }
        }
    }

    pub fn extract_i32(v: &VARIANT) -> Result<i32> {
        unsafe {
            let inner = &v.Anonymous.Anonymous;
            if inner.vt == VT_I4 {
                Ok(inner.Anonymous.lVal)
            } else if inner.vt == VT_I2 {
                Ok(inner.Anonymous.iVal as i32)
            } else {
                Err(anyhow!("Expected VT_I4, got vt={}", inner.vt.0))
            }
        }
    }

    pub fn extract_bstr(v: &VARIANT) -> Result<String> {
        unsafe {
            let inner = &v.Anonymous.Anonymous;
            if inner.vt == VT_BSTR {
                Ok(inner.Anonymous.bstrVal.to_string())
            } else {
                Err(anyhow!("Expected VT_BSTR, got vt={}", inner.vt.0))
            }
        }
    }

    pub fn extract_bool(v: &VARIANT) -> Result<bool> {
        unsafe {
            let inner = &v.Anonymous.Anonymous;
            if inner.vt == VT_BOOL {
                Ok(inner.Anonymous.boolVal.0 != 0)
            } else {
                Err(anyhow!("Expected VT_BOOL, got vt={}", inner.vt.0))
            }
        }
    }

    pub fn extract_f64(v: &VARIANT) -> Result<f64> {
        unsafe {
            let inner = &v.Anonymous.Anonymous;
            match inner.vt {
                VT_R8 => Ok(inner.Anonymous.dblVal),
                VT_R4 => Ok(inner.Anonymous.fltVal as f64),
                VT_I4 => Ok(inner.Anonymous.lVal as f64),
                VT_I2 => Ok(inner.Anonymous.iVal as f64),
                _ => Err(anyhow!("Expected numeric VARIANT, got vt={}", inner.vt.0)),
            }
        }
    }
}

#[cfg(windows)]
pub use imp::*;
