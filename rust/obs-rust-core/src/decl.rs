//! Function/signal declaration parser replacing `libobs/callback/decl.c`.

use core::ffi::{CStr, c_char, c_void};

use crate::obs_ffi::{bfree, bmalloc, bmemdup};

pub const CALL_PARAM_IN: u32 = 1 << 0;
pub const CALL_PARAM_OUT: u32 = 1 << 1;

/// Exact C-ABI mirror of `enum call_param_type` in `libobs/callback/calldata.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum CallParamType {
    Void = 0,
    Int = 1,
    Float = 2,
    Bool = 3,
    Ptr = 4,
    String = 5,
}

/// Exact C-ABI mirror of `struct decl_param` in `libobs/callback/decl.h`.
#[repr(C)]
#[derive(Copy, Clone)]
pub struct DeclParam {
    pub name: *mut c_char,
    pub r#type: CallParamType,
    pub flags: u32,
}

/// Exact C-ABI mirror of `DARRAY(struct decl_param)`.
#[repr(C)]
#[derive(Copy, Clone)]
pub struct DeclParamArray {
    pub array: *mut DeclParam,
    pub num: usize,
    pub capacity: usize,
}

/// Exact C-ABI mirror of `struct decl_info` in `libobs/callback/decl.h`.
#[repr(C)]
pub struct DeclInfo {
    pub name: *mut c_char,
    pub decl_string: *const c_char,
    pub params: DeclParamArray,
}

impl Default for DeclInfo {
    fn default() -> Self {
        Self {
            name: core::ptr::null_mut(),
            decl_string: core::ptr::null(),
            params: DeclParamArray {
                array: core::ptr::null_mut(),
                num: 0,
                capacity: 0,
            },
        }
    }
}

pub fn alloc_cstr(s: &str) -> *mut c_char {
    let bytes = s.as_bytes();
    // SAFETY: `bytes.len() + 1 > 0`; caller/C `decl_info_free` frees with `bfree`.
    let ptr = unsafe { bmalloc(bytes.len() + 1) }.cast::<u8>();
    unsafe {
        if !bytes.is_empty() {
            core::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
        }
        *ptr.add(bytes.len()) = 0;
    }
    ptr.cast::<c_char>()
}

pub unsafe fn free_decl_info(decl: &mut DeclInfo) {
    if !decl.params.array.is_null() {
        for i in 0..decl.params.num {
            let p = unsafe { &mut *decl.params.array.add(i) };
            unsafe {
                bfree(p.name.cast::<c_void>());
            }
            p.name = core::ptr::null_mut();
        }
        unsafe {
            bfree(decl.params.array.cast::<c_void>());
        }
    }
    unsafe {
        bfree(decl.name.cast::<c_void>());
    }
    *decl = DeclInfo::default();
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct ParsedParam {
    pub name: String,
    pub ty: CallParamType,
    pub flags: u32,
}

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct ParsedDecl {
    pub name: String,
    pub params: Vec<ParsedParam>,
}

fn parse_type(tok: &str, allow_void: bool) -> Option<CallParamType> {
    match tok {
        "int" => Some(CallParamType::Int),
        "float" => Some(CallParamType::Float),
        "bool" => Some(CallParamType::Bool),
        "ptr" => Some(CallParamType::Ptr),
        "string" => Some(CallParamType::String),
        "void" if allow_void => Some(CallParamType::Void),
        _ => None,
    }
}

fn is_reserved_name(s: &str) -> bool {
    matches!(
        s,
        "int" | "float" | "bool" | "ptr" | "string" | "void" | "return"
    )
}

#[derive(Copy, Clone, Eq, PartialEq)]
enum Tok<'a> {
    Ident(&'a str),
    Punct(u8),
}

fn tokenize(input: &str) -> Option<Vec<Tok<'_>>> {
    let bytes = input.as_bytes();
    let mut toks = Vec::new();
    let mut i = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // Support `//` or `/* */` comments just like cf_parser.
        if b == b'/' && i + 1 < bytes.len() {
            if bytes[i + 1] == b'/' {
                i += 2;
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            if bytes[i + 1] == b'*' {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(bytes.len());
                continue;
            }
        }
        if matches!(b, b'(' | b')' | b',') {
            toks.push(Tok::Punct(b));
            i += 1;
            continue;
        }
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let ident = core::str::from_utf8(&bytes[start..i]).ok()?;
            toks.push(Tok::Ident(ident));
            continue;
        }
        return None;
    }

    Some(toks)
}

pub fn parse_decl_str(decl_string: &str) -> Option<ParsedDecl> {
    let toks = tokenize(decl_string)?;
    let mut idx = 0usize;

    let Tok::Ident(ret_tok) = *toks.get(idx)? else {
        return None;
    };
    idx += 1;
    let ret_type = parse_type(ret_tok, true)?;

    let Tok::Ident(fn_name) = *toks.get(idx)? else {
        return None;
    };
    idx += 1;
    if is_reserved_name(fn_name) {
        return None;
    }

    if toks.get(idx) != Some(&Tok::Punct(b'(')) {
        return None;
    }
    idx += 1;

    let mut params = Vec::new();
    if toks.get(idx) != Some(&Tok::Punct(b')')) {
        loop {
            let mut flags = 0u32;
            let ty_tok = loop {
                let Tok::Ident(id) = *toks.get(idx)? else {
                    return None;
                };
                idx += 1;
                match id {
                    "in" => {
                        if (flags & CALL_PARAM_IN) != 0 {
                            return None;
                        }
                        flags |= CALL_PARAM_IN;
                    }
                    "out" => {
                        if (flags & CALL_PARAM_OUT) != 0 {
                            return None;
                        }
                        flags |= CALL_PARAM_OUT;
                    }
                    _ => break id,
                }
            };

            if flags == 0 {
                flags = CALL_PARAM_IN;
            }
            let ty = parse_type(ty_tok, false)?;

            let Tok::Ident(param_name) = *toks.get(idx)? else {
                return None;
            };
            idx += 1;

            if is_reserved_name(param_name) || params.iter().any(|p: &ParsedParam| p.name == param_name)
            {
                return None;
            }

            params.push(ParsedParam {
                name: param_name.to_owned(),
                ty,
                flags,
            });

            match toks.get(idx) {
                Some(Tok::Punct(b',')) => idx += 1,
                Some(Tok::Punct(b')')) => break,
                _ => {
                    // Match `cf_token_should_be(cfp, ",", ",", NULL)` in C `decl.c`:
                    // scan ahead for the next comma; if EOF is reached first (e.g.
                    // upstream OBS's `"void audio_sync(ptr source, int out int offset)"`),
                    // accept the declaration with the parameters parsed so far.
                    while idx < toks.len() && toks[idx] != Tok::Punct(b',') {
                        idx += 1;
                    }
                    if idx < toks.len() && toks[idx] == Tok::Punct(b',') {
                        idx += 1;
                    } else {
                        return Some(ParsedDecl {
                            name: fn_name.to_owned(),
                            params,
                        });
                    }
                }
            }
        }
    }

    if toks.get(idx) != Some(&Tok::Punct(b')')) {
        return None;
    }

    if ret_type != CallParamType::Void {
        params.push(ParsedParam {
            name: "return".to_owned(),
            ty: ret_type,
            flags: CALL_PARAM_OUT,
        });
    }

    Some(ParsedDecl {
        name: fn_name.to_owned(),
        params,
    })
}

/// C-ABI replacement for `parse_decl_string`.
///
/// # Safety
/// `decl` must be writable and `decl_string` must be a valid NUL-terminated UTF-8 string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn parse_decl_string(
    decl: *mut DeclInfo,
    decl_string: *const c_char,
) -> bool {
    if decl.is_null() || decl_string.is_null() {
        return false;
    }
    let Ok(decl_str) = unsafe { CStr::from_ptr(decl_string) }.to_str() else {
        return false;
    };

    let decl_ref = unsafe { &mut *decl };
    *decl_ref = DeclInfo::default();
    decl_ref.decl_string = decl_string;

    let Some(parsed) = parse_decl_str(decl_str) else {
        return false;
    };

    decl_ref.name = alloc_cstr(&parsed.name);

    if !parsed.params.is_empty() {
        let count = parsed.params.len();
        let byte_size = count * core::mem::size_of::<DeclParam>();
        let raw_params: Vec<DeclParam> = parsed
            .params
            .iter()
            .map(|p| DeclParam {
                name: alloc_cstr(&p.name),
                r#type: p.ty,
                flags: p.flags,
            })
            .collect();
        decl_ref.params.array =
            unsafe { bmemdup(raw_params.as_ptr().cast::<c_void>(), byte_size) }.cast::<DeclParam>();
        decl_ref.params.num = count;
        decl_ref.params.capacity = count;
    }

    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_obs_signal_and_proc_declarations() {
        let mut info = DeclInfo::default();
        unsafe {
            assert!(parse_decl_string(
                &mut info,
                c"bool get_info(in ptr source, out string label, int count)".as_ptr()
            ));
            assert_eq!(CStr::from_ptr(info.name).to_str().unwrap(), "get_info");
            assert_eq!(info.params.num, 4);

            let p0 = &*info.params.array.add(0);
            assert_eq!(CStr::from_ptr(p0.name).to_str().unwrap(), "source");
            assert_eq!(p0.r#type, CallParamType::Ptr);
            assert_eq!(p0.flags, CALL_PARAM_IN);

            let p1 = &*info.params.array.add(1);
            assert_eq!(CStr::from_ptr(p1.name).to_str().unwrap(), "label");
            assert_eq!(p1.r#type, CallParamType::String);
            assert_eq!(p1.flags, CALL_PARAM_OUT);

            let p3 = &*info.params.array.add(3);
            assert_eq!(CStr::from_ptr(p3.name).to_str().unwrap(), "return");
            assert_eq!(p3.r#type, CallParamType::Bool);
            assert_eq!(p3.flags, CALL_PARAM_OUT);

            free_decl_info(&mut info);

            assert!(!parse_decl_string(&mut info, c"void return(int a)".as_ptr()));
            assert!(!parse_decl_string(&mut info, c"void dup(int x, float x)".as_ptr()));

            // Upstream OBS `obs-source.c` line 96 typo recovered identically to `decl.c`.
            assert!(parse_decl_string(
                &mut info,
                c"void audio_sync(ptr source, int out int offset)".as_ptr()
            ));
            assert_eq!(CStr::from_ptr(info.name).to_str().unwrap(), "audio_sync");
            free_decl_info(&mut info);
        }
    }
}
