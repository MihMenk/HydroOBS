//! Shader parser replacing `libobs/graphics/shader-parser.c`.
//!
//! Preserves exact C ABI (`shader-parser.h`) and fast zero-allocation token/slice parsing
//! for `.shader` / `.effect` programs.

use core::ffi::{CStr, c_char, c_int, c_long};

use crate::bmem::{bfree, bmalloc, bmemdup, brealloc};
use crate::cf_lexer::{CfToken, CfTokenType, DArray, cf_lexer_lex, cf_preprocess};
#[cfg(test)]
use crate::cf_lexer::{cf_lexer_free, cf_lexer_init, cf_preprocessor_free, cf_preprocessor_init};
use crate::cf_parser::{CfParser, cf_adderror, cf_pass_pair};
use crate::dstr::astrcmpi;
use crate::lexer::{LEX_ERROR, LEX_WARNING, Strref, error_data_add, strref_cmp, valid_int_str};
#[cfg(test)]
use crate::lexer::{ErrorDArray, Lexer};

const PARSE_SUCCESS: c_int = 0;
const PARSE_CONTINUE: c_int = -1;
const PARSE_BREAK: c_int = -2;
const PARSE_UNEXPECTED_CONTINUE: c_int = -3;
const PARSE_UNEXPECTED_BREAK: c_int = -4;
const PARSE_EOF: c_int = -5;

#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum GsSampleFilter {
    Point = 0,
    Linear = 1,
    Anisotropic = 2,
    MinMagPointMipLinear = 3,
    MinPointMagLinearMipPoint = 4,
    MinPointMagMipLinear = 5,
    MinLinearMagMipPoint = 6,
    MinLinearMagPointMipLinear = 7,
    MinMagLinearMipPoint = 8,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum GsAddressMode {
    Clamp = 0,
    Wrap = 1,
    Mirror = 2,
    Border = 3,
    MirrorOnce = 4,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum GsShaderParamType {
    Unknown = 0,
    Bool = 1,
    Float = 2,
    Int = 3,
    String = 4,
    Vec2 = 5,
    Vec3 = 6,
    Vec4 = 7,
    Int2 = 8,
    Int3 = 9,
    Int4 = 10,
    Matrix4x4 = 11,
    Texture = 12,
}

#[repr(C)]
pub struct GsSamplerInfo {
    pub filter: GsSampleFilter,
    pub address_u: GsAddressMode,
    pub address_v: GsAddressMode,
    pub address_w: GsAddressMode,
    pub max_anisotropy: c_int,
    pub border_color: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ShaderVarType {
    None = 0,
    InOut = 1,
    Out = 2,
    Uniform = 3,
    Const = 4,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct ShaderVar {
    pub type_name: *mut c_char,
    pub name: *mut c_char,
    pub mapping: *mut c_char,
    pub var_type: ShaderVarType,
    pub array_count: c_int,
    pub gl_sampler_id: usize,
    pub default_val: DArray<u8>,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct ShaderSampler {
    pub name: *mut c_char,
    pub states: DArray<*mut c_char>,
    pub values: DArray<*mut c_char>,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct ShaderStruct {
    pub name: *mut c_char,
    pub vars: DArray<ShaderVar>,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct ShaderFunc {
    pub name: *mut c_char,
    pub return_type: *mut c_char,
    pub mapping: *mut c_char,
    pub params: DArray<ShaderVar>,
    pub start: *mut CfToken,
    pub end: *mut CfToken,
}

#[repr(C)]
pub struct ShaderParser {
    pub cfp: CfParser,
    pub params: DArray<ShaderVar>,
    pub structs: DArray<ShaderStruct>,
    pub samplers: DArray<ShaderSampler>,
    pub funcs: DArray<ShaderFunc>,
}

#[inline]
unsafe fn bstrdup_n(ptr: *const c_char, len: usize) -> *mut c_char {
    if ptr.is_null() {
        return core::ptr::null_mut();
    }
    let out = unsafe { bmalloc(len + 1).cast::<c_char>() };
    if len > 0 {
        unsafe { core::ptr::copy_nonoverlapping(ptr, out, len) };
    }
    unsafe { *out.add(len) = 0 };
    out
}

#[inline]
unsafe fn da_push_bytes(da: &mut DArray<u8>, bytes: &[u8]) {
    let need = da.num + bytes.len();
    unsafe { da.reserve(need) };
    if !bytes.is_empty() {
        unsafe {
            core::ptr::copy_nonoverlapping(bytes.as_ptr(), da.array.add(da.num), bytes.len());
        }
    }
    da.num = need;
}

#[inline]
unsafe fn c_bytes<'a>(ptr: *const c_char) -> &'a [u8] {
    if ptr.is_null() {
        &[]
    } else {
        unsafe { CStr::from_ptr(ptr) }.to_bytes()
    }
}

#[inline]
unsafe fn shader_var_zero() -> ShaderVar {
    ShaderVar {
        type_name: core::ptr::null_mut(),
        name: core::ptr::null_mut(),
        mapping: core::ptr::null_mut(),
        var_type: ShaderVarType::None,
        array_count: 0,
        gl_sampler_id: 0,
        default_val: DArray::empty(),
    }
}

#[inline]
unsafe fn shader_var_free(sv: &mut ShaderVar) {
    unsafe {
        bfree(sv.type_name.cast());
        bfree(sv.name.cast());
        bfree(sv.mapping.cast());
        sv.default_val.free();
    }
}

#[inline]
unsafe fn shader_sampler_free(ss: &mut ShaderSampler) {
    unsafe {
        for i in 0..ss.states.num {
            bfree((*ss.states.array.add(i)).cast());
        }
        for i in 0..ss.values.num {
            bfree((*ss.values.array.add(i)).cast());
        }
        bfree(ss.name.cast());
        ss.states.free();
        ss.values.free();
    }
}

#[inline]
unsafe fn shader_struct_free(ss: &mut ShaderStruct) {
    unsafe {
        for i in 0..ss.vars.num {
            shader_var_free(&mut *ss.vars.array.add(i));
        }
        bfree(ss.name.cast());
        ss.vars.free();
    }
}

#[inline]
unsafe fn shader_func_free(sf: &mut ShaderFunc) {
    unsafe {
        for i in 0..sf.params.num {
            shader_var_free(&mut *sf.params.array.add(i));
        }
        bfree(sf.name.cast());
        bfree(sf.return_type.cast());
        bfree(sf.mapping.cast());
        sf.params.free();
    }
}

#[inline]
unsafe fn cf_token_is(p: &CfParser, lit: &[u8]) -> bool {
    !p.cur_token.is_null() && unsafe { strref_cmp(&(*p.cur_token).str_ref, lit.as_ptr().cast()) } == 0
}

#[inline]
unsafe fn cf_next_token(p: &mut CfParser) -> bool {
    let mut cur = p.cur_token;
    if cur.is_null() {
        return false;
    }
    unsafe {
        let t = (*cur).token_type;
        if t != CfTokenType::SpaceTab && t != CfTokenType::Newline && t != CfTokenType::None {
            cur = cur.add(1);
        }
        while (*cur).token_type == CfTokenType::SpaceTab
            || (*cur).token_type == CfTokenType::Newline
        {
            cur = cur.add(1);
        }
        p.cur_token = cur;
        (*cur).token_type != CfTokenType::None
    }
}

#[inline]
unsafe fn cf_adderror_expecting(p: &mut CfParser, expected: *const c_char) {
    unsafe {
        cf_adderror(
            p,
            c"Expected '$1'".as_ptr(),
            LEX_ERROR,
            expected,
            core::ptr::null(),
            core::ptr::null(),
        );
    }
}

#[inline]
unsafe fn cf_adderror_unexpected_eof(p: &mut CfParser) {
    unsafe {
        cf_adderror(
            p,
            c"Unexpected EOF".as_ptr(),
            LEX_ERROR,
            core::ptr::null(),
            core::ptr::null(),
            core::ptr::null(),
        );
    }
}

#[inline]
unsafe fn cf_adderror_syntax_error(p: &mut CfParser) {
    unsafe {
        cf_adderror(
            p,
            c"Syntax error".as_ptr(),
            LEX_ERROR,
            core::ptr::null(),
            core::ptr::null(),
            core::ptr::null(),
        );
    }
}

#[inline]
unsafe fn cf_next_valid_token(p: &mut CfParser) -> bool {
    if !unsafe { cf_next_token(p) } {
        unsafe { cf_adderror_unexpected_eof(p) };
        return false;
    }
    true
}

#[inline]
unsafe fn cf_go_to_token(p: &mut CfParser, str1: &[u8], str2: Option<&[u8]>) -> bool {
    while unsafe { cf_next_token(p) } {
        if unsafe { cf_token_is(p, str1) } {
            return true;
        }
        if let Some(s2) = str2
            && unsafe { cf_token_is(p, s2) }
        {
            return true;
        }
        if unsafe { *(*p.cur_token).str_ref.array } == b'{' as c_char {
            if !unsafe { cf_pass_pair(p, b'{' as c_char, b'}' as c_char) } {
                break;
            }
        }
    }
    false
}

#[inline]
unsafe fn cf_go_to_valid_token(p: &mut CfParser, str1: &[u8], str2: Option<&[u8]>) -> bool {
    if !unsafe { cf_go_to_token(p, str1, str2) } {
        unsafe { cf_adderror_unexpected_eof(p) };
        return false;
    }
    true
}

#[inline]
unsafe fn cf_next_token_should_be(
    p: &mut CfParser,
    expected: &[u8],
    goto1: Option<&[u8]>,
    goto2: Option<&[u8]>,
) -> c_int {
    if !unsafe { cf_next_token(p) } {
        unsafe { cf_adderror_unexpected_eof(p) };
        return PARSE_EOF;
    }
    if unsafe { cf_token_is(p, expected) } {
        return PARSE_SUCCESS;
    }
    if let Some(g1) = goto1 {
        if !unsafe { cf_go_to_token(p, g1, goto2) } {
            return PARSE_EOF;
        }
    }
    unsafe { cf_adderror_expecting(p, expected.as_ptr().cast()) };
    PARSE_CONTINUE
}

#[inline]
unsafe fn cf_peek_valid_token(p: &mut CfParser, peek: &mut CfToken) -> bool {
    let saved = p.cur_token;
    let success = unsafe { cf_next_token(p) };
    if !p.cur_token.is_null() {
        *peek = unsafe { *p.cur_token };
    }
    p.cur_token = saved;
    if !success {
        unsafe { cf_adderror_unexpected_eof(p) };
    }
    success
}

#[inline]
unsafe fn cf_token_is_type(
    p: &mut CfParser,
    token_type: CfTokenType,
    type_expected: &[u8],
    goto_token: Option<&[u8]>,
) -> c_int {
    if unsafe { (*p.cur_token).token_type } != token_type {
        unsafe { cf_adderror_expecting(p, type_expected.as_ptr().cast()) };
        if let Some(gt) = goto_token {
            if !unsafe { cf_go_to_valid_token(p, gt, None) } {
                return PARSE_EOF;
            }
        }
        return PARSE_CONTINUE;
    }
    PARSE_SUCCESS
}

#[inline]
unsafe fn cf_copy_token(p: &CfParser, dst: &mut *mut c_char) {
    let sr = unsafe { &(*p.cur_token).str_ref };
    *dst = unsafe { bstrdup_n(sr.array, sr.len) };
}

#[inline]
unsafe fn cf_get_name(
    p: &mut CfParser,
    dst: &mut *mut c_char,
    name: &[u8],
    goto_token: Option<&[u8]>,
) -> c_int {
    let errcode = unsafe { cf_token_is_type(p, CfTokenType::Name, name, goto_token) };
    if errcode != PARSE_SUCCESS {
        return errcode;
    }
    unsafe { cf_copy_token(p, dst) };
    PARSE_SUCCESS
}

#[inline]
unsafe fn cf_next_name(
    p: &mut CfParser,
    dst: &mut *mut c_char,
    name: &[u8],
    goto_token: Option<&[u8]>,
) -> c_int {
    if !unsafe { cf_next_valid_token(p) } {
        return PARSE_EOF;
    }
    unsafe { cf_get_name(p, dst, name, goto_token) }
}

#[inline]
unsafe fn cf_next_token_copy(p: &mut CfParser, dst: &mut *mut c_char) -> c_int {
    if !unsafe { cf_next_valid_token(p) } {
        return PARSE_EOF;
    }
    unsafe { cf_copy_token(p, dst) };
    PARSE_SUCCESS
}

#[inline]
fn is_c_whitespace(ch: u8) -> bool {
    matches!(ch, b' ' | b'\r' | b'\t' | b'\n')
}

fn parse_c_long(ptr: *const c_char, radix: u32) -> c_long {
    if ptr.is_null() {
        return 0;
    }
    let s = unsafe { c_bytes(ptr) };
    let mut i = 0usize;
    while i < s.len() && is_c_whitespace(s[i]) {
        i += 1;
    }
    let mut neg = false;
    if i < s.len() && s[i] == b'-' {
        neg = true;
        i += 1;
    } else if i < s.len() && s[i] == b'+' {
        i += 1;
    }
    if radix == 16 && i + 1 < s.len() && s[i] == b'0' && (s[i + 1] == b'x' || s[i + 1] == b'X') {
        i += 2;
    }
    let mut acc: u64 = 0;
    while i < s.len() {
        let d = match s[i] {
            b'0'..=b'9' => (s[i] - b'0') as u64,
            b'a'..=b'f' if radix == 16 => (s[i] - b'a' + 10) as u64,
            b'A'..=b'F' if radix == 16 => (s[i] - b'A' + 10) as u64,
            _ => break,
        };
        if d >= radix as u64 {
            break;
        }
        acc = acc.saturating_mul(radix as u64).saturating_add(d);
        i += 1;
    }
    if neg {
        (-(acc.min(i32::MAX as u64 + 1) as i64)) as c_long
    } else {
        acc.min(i32::MAX as u64) as c_long
    }
}

fn parse_c_float(ptr: *const c_char) -> f32 {
    if ptr.is_null() {
        return 0.0;
    }
    let s = unsafe { c_bytes(ptr) };
    let mut i = 0usize;
    while i < s.len() && is_c_whitespace(s[i]) {
        i += 1;
    }
    let start = i;
    if i < s.len() && (s[i] == b'+' || s[i] == b'-') {
        i += 1;
    }
    let mut has_digit = false;
    while i < s.len() && s[i].is_ascii_digit() {
        has_digit = true;
        i += 1;
    }
    if i < s.len() && s[i] == b'.' {
        i += 1;
        while i < s.len() && s[i].is_ascii_digit() {
            has_digit = true;
            i += 1;
        }
    }
    if has_digit && i < s.len() && (s[i] == b'e' || s[i] == b'E') {
        let save = i;
        i += 1;
        if i < s.len() && (s[i] == b'+' || s[i] == b'-') {
            i += 1;
        }
        let exp_start = i;
        while i < s.len() && s[i].is_ascii_digit() {
            i += 1;
        }
        if i == exp_start {
            i = save;
        }
    }
    if !has_digit {
        return 0.0;
    }
    core::str::from_utf8(&s[start..i])
        .ok()
        .and_then(|num| num.parse::<f64>().ok())
        .unwrap_or(0.0) as f32
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn get_shader_param_type(type_ptr: *const c_char) -> GsShaderParamType {
    match unsafe { c_bytes(type_ptr) } {
        b"float" => GsShaderParamType::Float,
        b"float2" => GsShaderParamType::Vec2,
        b"float3" => GsShaderParamType::Vec3,
        b"float4" => GsShaderParamType::Vec4,
        b"int2" => GsShaderParamType::Int2,
        b"int3" => GsShaderParamType::Int3,
        b"int4" => GsShaderParamType::Int4,
        s if s.starts_with(b"texture") => GsShaderParamType::Texture,
        b"float4x4" => GsShaderParamType::Matrix4x4,
        b"bool" => GsShaderParamType::Bool,
        b"int" => GsShaderParamType::Int,
        b"string" => GsShaderParamType::String,
        _ => GsShaderParamType::Unknown,
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn get_sample_filter(filter: *const c_char) -> GsSampleFilter {
    if filter.is_null() {
        return GsSampleFilter::Linear;
    }
    if unsafe { astrcmpi(filter, c"Anisotropy".as_ptr()) } == 0 {
        GsSampleFilter::Anisotropic
    } else if unsafe { astrcmpi(filter, c"Point".as_ptr()) } == 0
        || unsafe { c_bytes(filter) } == b"MIN_MAG_MIP_POINT"
    {
        GsSampleFilter::Point
    } else if unsafe { astrcmpi(filter, c"Linear".as_ptr()) } == 0
        || unsafe { c_bytes(filter) } == b"MIN_MAG_MIP_LINEAR"
    {
        GsSampleFilter::Linear
    } else {
        match unsafe { c_bytes(filter) } {
            b"MIN_MAG_POINT_MIP_LINEAR" => GsSampleFilter::MinMagPointMipLinear,
            b"MIN_POINT_MAG_LINEAR_MIP_POINT" => GsSampleFilter::MinPointMagLinearMipPoint,
            b"MIN_POINT_MAG_MIP_LINEAR" => GsSampleFilter::MinPointMagMipLinear,
            b"MIN_LINEAR_MAG_MIP_POINT" => GsSampleFilter::MinLinearMagMipPoint,
            b"MIN_LINEAR_MAG_POINT_MIP_LINEAR" => GsSampleFilter::MinLinearMagPointMipLinear,
            b"MIN_MAG_LINEAR_MIP_POINT" => GsSampleFilter::MinMagLinearMipPoint,
            _ => GsSampleFilter::Linear,
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn get_address_mode(mode: *const c_char) -> GsAddressMode {
    if mode.is_null() {
        return GsAddressMode::Clamp;
    }
    if unsafe { astrcmpi(mode, c"Wrap".as_ptr()) } == 0
        || unsafe { astrcmpi(mode, c"Repeat".as_ptr()) } == 0
    {
        GsAddressMode::Wrap
    } else if unsafe { astrcmpi(mode, c"Clamp".as_ptr()) } == 0
        || unsafe { astrcmpi(mode, c"None".as_ptr()) } == 0
    {
        GsAddressMode::Clamp
    } else if unsafe { astrcmpi(mode, c"Mirror".as_ptr()) } == 0 {
        GsAddressMode::Mirror
    } else if unsafe { astrcmpi(mode, c"Border".as_ptr()) } == 0 {
        GsAddressMode::Border
    } else if unsafe { astrcmpi(mode, c"MirrorOnce".as_ptr()) } == 0 {
        GsAddressMode::MirrorOnce
    } else {
        GsAddressMode::Clamp
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn shader_sampler_convert(
    ss: *mut ShaderSampler,
    info: *mut GsSamplerInfo,
) {
    if info.is_null() {
        return;
    }
    let out = unsafe { &mut *info };
    *out = GsSamplerInfo {
        filter: GsSampleFilter::Point,
        address_u: GsAddressMode::Clamp,
        address_v: GsAddressMode::Clamp,
        address_w: GsAddressMode::Clamp,
        max_anisotropy: 1,
        border_color: 0,
    };
    if ss.is_null() {
        return;
    }
    let sampler = unsafe { &*ss };
    for i in 0..sampler.states.num {
        let state = unsafe { *sampler.states.array.add(i) };
        let value = unsafe { *sampler.values.array.add(i) };
        if unsafe { astrcmpi(state, c"Filter".as_ptr()) } == 0 {
            out.filter = unsafe { get_sample_filter(value) };
        } else if unsafe { astrcmpi(state, c"AddressU".as_ptr()) } == 0 {
            out.address_u = unsafe { get_address_mode(value) };
        } else if unsafe { astrcmpi(state, c"AddressV".as_ptr()) } == 0 {
            out.address_v = unsafe { get_address_mode(value) };
        } else if unsafe { astrcmpi(state, c"AddressW".as_ptr()) } == 0 {
            out.address_w = unsafe { get_address_mode(value) };
        } else if unsafe { astrcmpi(state, c"MaxAnisotropy".as_ptr()) } == 0 {
            out.max_anisotropy = parse_c_long(value, 10) as c_int;
        } else if unsafe { astrcmpi(state, c"BorderColor".as_ptr()) } == 0
            && !value.is_null()
            && unsafe { *value } != 0
        {
            out.border_color = parse_c_long(unsafe { value.add(1) }, 16) as u32;
        }
    }
}

unsafe fn sp_parse_sampler_state_item(sp: &mut ShaderParser, ss: &mut ShaderSampler) -> c_int {
    let mut state: *mut c_char = core::ptr::null_mut();
    let mut value: *mut c_char = core::ptr::null_mut();

    let mut ret = unsafe { cf_next_name(&mut sp.cfp, &mut state, b"state name\0", Some(b";\0")) };
    if ret != PARSE_SUCCESS {
        unsafe {
            bfree(state.cast());
            bfree(value.cast());
        }
        return ret;
    }

    ret = unsafe { cf_next_token_should_be(&mut sp.cfp, b"=\0", Some(b";\0"), None) };
    if ret != PARSE_SUCCESS {
        unsafe {
            bfree(state.cast());
            bfree(value.cast());
        }
        return ret;
    }

    ret = unsafe { cf_next_token_copy(&mut sp.cfp, &mut value) };
    if ret != PARSE_SUCCESS {
        unsafe {
            bfree(state.cast());
            bfree(value.cast());
        }
        return ret;
    }

    ret = unsafe { cf_next_token_should_be(&mut sp.cfp, b";\0", Some(b";\0"), None) };
    if ret != PARSE_SUCCESS {
        unsafe {
            bfree(state.cast());
            bfree(value.cast());
        }
        return ret;
    }

    unsafe {
        ss.states.push_back(&state);
        ss.values.push_back(&value);
    }
    ret
}

unsafe fn sp_parse_sampler_state(sp: &mut ShaderParser) {
    let mut ss = ShaderSampler {
        name: core::ptr::null_mut(),
        states: DArray::empty(),
        values: DArray::empty(),
    };
    let mut peek = CfToken {
        lex: core::ptr::null(),
        str_ref: Strref {
            array: core::ptr::null(),
            len: 0,
        },
        unmerged_str: Strref {
            array: core::ptr::null(),
            len: 0,
        },
        token_type: CfTokenType::None,
    };

    if unsafe { cf_next_name(&mut sp.cfp, &mut ss.name, b"name\0", Some(b";\0")) } != PARSE_SUCCESS
        || unsafe { cf_next_token_should_be(&mut sp.cfp, b"{\0", Some(b";\0"), None) }
            != PARSE_SUCCESS
        || !unsafe { cf_peek_valid_token(&mut sp.cfp, &mut peek) }
    {
        unsafe { shader_sampler_free(&mut ss) };
        return;
    }

    while unsafe { strref_cmp(&peek.str_ref, c"}".as_ptr()) } != 0 {
        let ret = unsafe { sp_parse_sampler_state_item(sp, &mut ss) };
        if ret == PARSE_EOF || !unsafe { cf_peek_valid_token(&mut sp.cfp, &mut peek) } {
            unsafe { shader_sampler_free(&mut ss) };
            return;
        }
    }

    if unsafe { cf_next_token_should_be(&mut sp.cfp, b"}\0", Some(b";\0"), None) } != PARSE_SUCCESS
        || unsafe { cf_next_token_should_be(&mut sp.cfp, b";\0", None, None) } != PARSE_SUCCESS
    {
        unsafe { shader_sampler_free(&mut ss) };
        return;
    }

    unsafe { sp.samplers.push_back(&ss) };
}

unsafe fn sp_parse_struct_var(sp: &mut ShaderParser, var: &mut ShaderVar) -> c_int {
    if !unsafe { cf_next_valid_token(&mut sp.cfp) } {
        return PARSE_EOF;
    }
    if unsafe { cf_token_is(&sp.cfp, b";\0") } {
        return PARSE_CONTINUE;
    }
    if unsafe { cf_token_is(&sp.cfp, b"}\0") } {
        return PARSE_BREAK;
    }

    let mut code = unsafe {
        cf_token_is_type(&mut sp.cfp, CfTokenType::Name, b"type name\0", Some(b";\0"))
    };
    if code != PARSE_SUCCESS {
        return code;
    }
    unsafe { cf_copy_token(&sp.cfp, &mut var.type_name) };

    if !unsafe { cf_next_valid_token(&mut sp.cfp) } {
        return PARSE_EOF;
    }
    if unsafe { cf_token_is(&sp.cfp, b";\0") } {
        return PARSE_UNEXPECTED_CONTINUE;
    }
    if unsafe { cf_token_is(&sp.cfp, b"}\0") } {
        return PARSE_UNEXPECTED_BREAK;
    }

    code = unsafe {
        cf_token_is_type(
            &mut sp.cfp,
            CfTokenType::Name,
            b"variable name\0",
            Some(b";\0"),
        )
    };
    if code != PARSE_SUCCESS {
        return code;
    }
    unsafe { cf_copy_token(&sp.cfp, &mut var.name) };

    if !unsafe { cf_next_valid_token(&mut sp.cfp) } {
        return PARSE_EOF;
    }

    if unsafe { cf_token_is(&sp.cfp, b":\0") } {
        if !unsafe { cf_next_valid_token(&mut sp.cfp) } {
            return PARSE_EOF;
        }
        if unsafe { cf_token_is(&sp.cfp, b";\0") } {
            return PARSE_UNEXPECTED_CONTINUE;
        }
        if unsafe { cf_token_is(&sp.cfp, b"}\0") } {
            return PARSE_UNEXPECTED_BREAK;
        }
        code = unsafe {
            cf_token_is_type(
                &mut sp.cfp,
                CfTokenType::Name,
                b"mapping name\0",
                Some(b";\0"),
            )
        };
        if code != PARSE_SUCCESS {
            return code;
        }
        unsafe { cf_copy_token(&sp.cfp, &mut var.mapping) };

        if !unsafe { cf_next_valid_token(&mut sp.cfp) } {
            return PARSE_EOF;
        }
    }

    if !unsafe { cf_token_is(&sp.cfp, b";\0") } {
        if !unsafe { cf_go_to_valid_token(&mut sp.cfp, b";\0", Some(b"}\0")) } {
            return PARSE_EOF;
        }
        return PARSE_CONTINUE;
    }

    PARSE_SUCCESS
}

unsafe fn sp_parse_struct(sp: &mut ShaderParser) {
    let mut ss = ShaderStruct {
        name: core::ptr::null_mut(),
        vars: DArray::empty(),
    };

    if unsafe { cf_next_name(&mut sp.cfp, &mut ss.name, b"name\0", Some(b";\0")) } != PARSE_SUCCESS
        || unsafe { cf_next_token_should_be(&mut sp.cfp, b"{\0", Some(b";\0"), None) }
            != PARSE_SUCCESS
    {
        unsafe { shader_struct_free(&mut ss) };
        return;
    }

    loop {
        let mut var = unsafe { shader_var_zero() };
        match unsafe { sp_parse_struct_var(sp, &mut var) } {
            PARSE_UNEXPECTED_CONTINUE => {
                unsafe {
                    cf_adderror_syntax_error(&mut sp.cfp);
                    shader_var_free(&mut var);
                }
                continue;
            }
            PARSE_CONTINUE => {
                unsafe { shader_var_free(&mut var) };
                continue;
            }
            PARSE_UNEXPECTED_BREAK => {
                unsafe {
                    cf_adderror_syntax_error(&mut sp.cfp);
                    shader_var_free(&mut var);
                }
                break;
            }
            PARSE_BREAK => {
                unsafe { shader_var_free(&mut var) };
                break;
            }
            PARSE_EOF => {
                unsafe {
                    shader_var_free(&mut var);
                    shader_struct_free(&mut ss);
                }
                return;
            }
            _ => {}
        }
        unsafe { ss.vars.push_back(&var) };
    }

    if unsafe { cf_next_token_should_be(&mut sp.cfp, b";\0", None, None) } != PARSE_SUCCESS {
        unsafe { shader_struct_free(&mut ss) };
        return;
    }

    unsafe { sp.structs.push_back(&ss) };
}

unsafe fn sp_check_for_keyword(sp: &mut ShaderParser, keyword: &[u8], val: &mut bool) -> c_int {
    let new_val = unsafe { cf_token_is(&sp.cfp, keyword) };
    if new_val {
        if !unsafe { cf_next_valid_token(&mut sp.cfp) } {
            return PARSE_EOF;
        }
        if *val {
            unsafe {
                cf_adderror(
                    &mut sp.cfp,
                    c"'$1' keyword already specified".as_ptr(),
                    LEX_WARNING,
                    keyword.as_ptr().cast(),
                    core::ptr::null(),
                    core::ptr::null(),
                );
            }
        }
        *val = true;
        return PARSE_CONTINUE;
    }
    PARSE_SUCCESS
}

unsafe fn sp_parse_func_param(sp: &mut ShaderParser, var: &mut ShaderVar) -> c_int {
    if !unsafe { cf_next_valid_token(&mut sp.cfp) } {
        return PARSE_EOF;
    }

    let mut var_type_keyword = false;
    let kw_table: [(&[u8], ShaderVarType); 4] = [
        (b"in\0", ShaderVarType::None),
        (b"inout\0", ShaderVarType::InOut),
        (b"out\0", ShaderVarType::Out),
        (b"uniform\0", ShaderVarType::Uniform),
    ];
    for (kw, vt) in kw_table {
        if !var_type_keyword {
            let code = unsafe { sp_check_for_keyword(sp, kw, &mut var_type_keyword) };
            if code == PARSE_EOF {
                return PARSE_EOF;
            }
            if var_type_keyword {
                var.var_type = vt;
            }
        }
    }

    let mut code = unsafe { cf_get_name(&mut sp.cfp, &mut var.type_name, b"type\0", Some(b")\0")) };
    if code != PARSE_SUCCESS {
        return code;
    }

    code = unsafe { cf_next_name(&mut sp.cfp, &mut var.name, b"name\0", Some(b")\0")) };
    if code != PARSE_SUCCESS {
        return code;
    }

    if !unsafe { cf_next_valid_token(&mut sp.cfp) } {
        return PARSE_EOF;
    }

    if unsafe { cf_token_is(&sp.cfp, b":\0") } {
        code = unsafe {
            cf_next_name(
                &mut sp.cfp,
                &mut var.mapping,
                b"mapping specifier\0",
                Some(b")\0"),
            )
        };
        if code != PARSE_SUCCESS {
            return code;
        }
        if !unsafe { cf_next_valid_token(&mut sp.cfp) } {
            return PARSE_EOF;
        }
    }

    PARSE_SUCCESS
}

unsafe fn sp_parse_func_params(sp: &mut ShaderParser, func: &mut ShaderFunc) -> bool {
    let mut peek = CfToken {
        lex: core::ptr::null(),
        str_ref: Strref {
            array: core::ptr::null(),
            len: 0,
        },
        unmerged_str: Strref {
            array: core::ptr::null(),
            len: 0,
        },
        token_type: CfTokenType::None,
    };
    if !unsafe { cf_peek_valid_token(&mut sp.cfp, &mut peek) } {
        return false;
    }
    if unsafe { *peek.str_ref.array } == b')' as c_char {
        unsafe { cf_next_token(&mut sp.cfp) };
        return true;
    }

    loop {
        let mut var = unsafe { shader_var_zero() };
        if !unsafe { cf_token_is(&sp.cfp, b"(\0") } && !unsafe { cf_token_is(&sp.cfp, b",\0") } {
            unsafe { cf_adderror_syntax_error(&mut sp.cfp) };
        }
        let code = unsafe { sp_parse_func_param(sp, &mut var) };
        if code != PARSE_SUCCESS {
            unsafe { shader_var_free(&mut var) };
            if code == PARSE_CONTINUE {
                return true;
            }
            if code == PARSE_EOF {
                return false;
            }
        } else {
            unsafe { func.params.push_back(&var) };
        }
        if unsafe { cf_token_is(&sp.cfp, b")\0") } {
            break;
        }
    }
    true
}

unsafe fn sp_parse_function(
    sp: &mut ShaderParser,
    return_type: *mut c_char,
    name: *mut c_char,
) {
    let mut func = ShaderFunc {
        name,
        return_type,
        mapping: core::ptr::null_mut(),
        params: DArray::empty(),
        start: core::ptr::null_mut(),
        end: core::ptr::null_mut(),
    };

    if !unsafe { sp_parse_func_params(sp, &mut func) }
        || !unsafe { cf_next_valid_token(&mut sp.cfp) }
    {
        unsafe { shader_func_free(&mut func) };
        return;
    }

    if unsafe { cf_token_is(&sp.cfp, b":\0") } {
        let mut mapping: *mut c_char = core::ptr::null_mut();
        if unsafe { cf_next_name(&mut sp.cfp, &mut mapping, b"mapping\0", Some(b"{\0")) }
            != PARSE_SUCCESS
        {
            unsafe { shader_func_free(&mut func) };
            return;
        }
        func.mapping = mapping;
        if !unsafe { cf_next_valid_token(&mut sp.cfp) } {
            unsafe { shader_func_free(&mut func) };
            return;
        }
    }

    if !unsafe { cf_token_is(&sp.cfp, b"{\0") } {
        unsafe {
            cf_adderror_expecting(&mut sp.cfp, c"{".as_ptr());
            shader_func_free(&mut func);
        }
        return;
    }

    func.start = sp.cfp.cur_token;
    if !unsafe { cf_pass_pair(&mut sp.cfp, b'{' as c_char, b'}' as c_char) } {
        unsafe { shader_func_free(&mut func) };
        return;
    }

    unsafe { cf_next_token(&mut sp.cfp) };
    func.end = sp.cfp.cur_token;
    unsafe { sp.funcs.push_back(&func) };
}

unsafe fn sp_parse_param_array(sp: &mut ShaderParser, param: &mut ShaderVar) -> bool {
    if !unsafe { cf_next_valid_token(&mut sp.cfp) } {
        return false;
    }
    let tok = unsafe { &*sp.cfp.cur_token };
    if tok.token_type != CfTokenType::Num || !unsafe { valid_int_str(tok.str_ref.array, tok.str_ref.len) } {
        return false;
    }
    param.array_count = parse_c_long(tok.str_ref.array, 10) as c_int;

    if unsafe { cf_next_token_should_be(&mut sp.cfp, b"]\0", Some(b";\0"), None) } == PARSE_EOF {
        return false;
    }
    unsafe { cf_next_valid_token(&mut sp.cfp) }
}

unsafe fn sp_parse_param_assign_intfloat(
    sp: &mut ShaderParser,
    param: &mut ShaderVar,
    is_float: bool,
) -> c_int {
    if !unsafe { cf_next_valid_token(&mut sp.cfp) } {
        return PARSE_EOF;
    }
    let mut is_negative = false;
    if unsafe { cf_token_is(&sp.cfp, b"-\0") } {
        is_negative = true;
        if !unsafe { cf_next_token(&mut sp.cfp) } {
            return PARSE_EOF;
        }
    }

    let code = unsafe {
        cf_token_is_type(
            &mut sp.cfp,
            CfTokenType::Num,
            b"numeric value\0",
            Some(b";\0"),
        )
    };
    if code != PARSE_SUCCESS {
        return code;
    }

    let tok_ptr = unsafe { (*sp.cfp.cur_token).str_ref.array };
    if is_float {
        let mut f = parse_c_float(tok_ptr);
        if is_negative {
            f = -f;
        }
        unsafe { da_push_bytes(&mut param.default_val, &f.to_ne_bytes()) };
    } else {
        let mut l = parse_c_long(tok_ptr, 10);
        if is_negative {
            l = -l;
        }
        unsafe { da_push_bytes(&mut param.default_val, &l.to_ne_bytes()) };
    }
    PARSE_SUCCESS
}

unsafe fn sp_parse_param_assign_float_array(sp: &mut ShaderParser, param: &mut ShaderVar) -> c_int {
    let tb = unsafe { c_bytes(param.type_name) };
    let rest = if tb.len() > 5 { &tb[5..] } else { &[][..] };

    let r0 = rest.first().copied().unwrap_or(0);
    if !(b'1'..=b'4').contains(&r0) {
        unsafe {
            cf_adderror(
                &mut sp.cfp,
                c"Invalid row count".as_ptr(),
                LEX_ERROR,
                core::ptr::null(),
                core::ptr::null(),
                core::ptr::null(),
            );
        }
    }
    let mut float_count = (r0 as i32) - (b'0' as i32);
    if rest.get(1).copied() == Some(b'x') {
        let r2 = rest.get(2).copied().unwrap_or(0);
        if !(b'1'..=b'4').contains(&r2) {
            unsafe {
                cf_adderror(
                    &mut sp.cfp,
                    c"Invalid column count".as_ptr(),
                    LEX_ERROR,
                    core::ptr::null(),
                    core::ptr::null(),
                    core::ptr::null(),
                );
            }
        }
        float_count *= (r2 as i32) - (b'0' as i32);
    }

    let mut code = unsafe { cf_next_token_should_be(&mut sp.cfp, b"{\0", Some(b";\0"), None) };
    if code != PARSE_SUCCESS {
        return code;
    }

    for i in 0..float_count {
        let next: &[u8] = if i + 1 < float_count { b",\0" } else { b"}\0" };
        code = unsafe { sp_parse_param_assign_intfloat(sp, param, true) };
        if code != PARSE_SUCCESS {
            return code;
        }
        code = unsafe { cf_next_token_should_be(&mut sp.cfp, next, Some(b";\0"), None) };
        if code != PARSE_SUCCESS {
            return code;
        }
    }

    PARSE_SUCCESS
}

unsafe fn sp_parse_param_assignment_val(sp: &mut ShaderParser, param: &mut ShaderVar) -> c_int {
    let tb = unsafe { c_bytes(param.type_name) };
    if tb == b"int" {
        return unsafe { sp_parse_param_assign_intfloat(sp, param, false) };
    } else if tb == b"float" {
        return unsafe { sp_parse_param_assign_intfloat(sp, param, true) };
    } else if tb.starts_with(b"float") {
        return unsafe { sp_parse_param_assign_float_array(sp, param) };
    }

    unsafe {
        cf_adderror(
            &mut sp.cfp,
            c"Invalid type '$1' used for assignment".as_ptr(),
            LEX_ERROR,
            param.type_name,
            core::ptr::null(),
            core::ptr::null(),
        );
    }
    PARSE_CONTINUE
}

unsafe fn sp_parse_param(
    sp: &mut ShaderParser,
    type_name: *mut c_char,
    name: *mut c_char,
    is_const: bool,
    is_uniform: bool,
) {
    let mut param = ShaderVar {
        type_name,
        name,
        mapping: core::ptr::null_mut(),
        var_type: if is_uniform {
            ShaderVarType::Uniform
        } else if is_const {
            ShaderVarType::Const
        } else {
            ShaderVarType::None
        },
        array_count: 0,
        gl_sampler_id: usize::MAX,
        default_val: DArray::empty(),
    };

    if unsafe { cf_token_is(&sp.cfp, b";\0") } {
        unsafe { sp.params.push_back(&param) };
        return;
    }
    if unsafe { cf_token_is(&sp.cfp, b"[\0") } && !unsafe { sp_parse_param_array(sp, &mut param) } {
        unsafe { shader_var_free(&mut param) };
        return;
    }
    if unsafe { cf_token_is(&sp.cfp, b"=\0") } {
        if unsafe { sp_parse_param_assignment_val(sp, &mut param) } != PARSE_SUCCESS
            || !unsafe { cf_next_valid_token(&mut sp.cfp) }
        {
            unsafe { shader_var_free(&mut param) };
            return;
        }
    }
    if !unsafe { cf_token_is(&sp.cfp, b";\0") } {
        unsafe { shader_var_free(&mut param) };
        return;
    }

    unsafe { sp.params.push_back(&param) };
}

unsafe fn sp_get_var_specifiers(
    sp: &mut ShaderParser,
    is_const: &mut bool,
    is_uniform: &mut bool,
) -> bool {
    loop {
        let code_c = unsafe { sp_check_for_keyword(sp, b"const\0", is_const) };
        if code_c == PARSE_EOF {
            return false;
        }
        if code_c == PARSE_CONTINUE {
            continue;
        }

        let code_u = unsafe { sp_check_for_keyword(sp, b"uniform\0", is_uniform) };
        if code_u == PARSE_EOF {
            return false;
        }
        if code_u == PARSE_CONTINUE {
            continue;
        }
        break;
    }
    true
}

unsafe fn sp_parse_other(sp: &mut ShaderParser) {
    let mut is_const = false;
    let mut is_uniform = false;
    let mut type_name: *mut c_char = core::ptr::null_mut();
    let mut name: *mut c_char = core::ptr::null_mut();

    if !unsafe { sp_get_var_specifiers(sp, &mut is_const, &mut is_uniform) }
        || unsafe { cf_get_name(&mut sp.cfp, &mut type_name, b"type\0", Some(b";\0")) }
            != PARSE_SUCCESS
        || unsafe { cf_next_name(&mut sp.cfp, &mut name, b"name\0", Some(b";\0")) }
            != PARSE_SUCCESS
        || !unsafe { cf_next_valid_token(&mut sp.cfp) }
    {
        unsafe {
            bfree(type_name.cast());
            bfree(name.cast());
        }
        return;
    }

    if unsafe { cf_token_is(&sp.cfp, b"(\0") } {
        if is_const {
            unsafe {
                cf_adderror(
                    &mut sp.cfp,
                    c"'$1' keyword cannot be used with a function".as_ptr(),
                    LEX_ERROR,
                    c"const".as_ptr(),
                    core::ptr::null(),
                    core::ptr::null(),
                );
            }
        }
        if is_uniform {
            unsafe {
                cf_adderror(
                    &mut sp.cfp,
                    c"'$1' keyword cannot be used with a function".as_ptr(),
                    LEX_ERROR,
                    c"uniform".as_ptr(),
                    core::ptr::null(),
                    core::ptr::null(),
                );
            }
        }
        unsafe { sp_parse_function(sp, type_name, name) };
    } else {
        unsafe { sp_parse_param(sp, type_name, name, is_const, is_uniform) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn shader_parse(
    sp_ptr: *mut ShaderParser,
    shader: *const c_char,
    file: *const c_char,
) -> bool {
    if sp_ptr.is_null() {
        return false;
    }
    let sp = unsafe { &mut *sp_ptr };
    if !unsafe { cf_lexer_lex(&mut sp.cfp.lex, shader, file) } {
        return false;
    }
    if !unsafe { cf_preprocess(&mut sp.cfp.pp, &mut sp.cfp.lex, &mut sp.cfp.error_list) } {
        return false;
    }
    sp.cfp.cur_token = sp.cfp.pp.tokens.array;

    while !sp.cfp.cur_token.is_null()
        && unsafe { (*sp.cfp.cur_token).token_type != CfTokenType::None }
    {
        if unsafe { cf_token_is(&sp.cfp, b";\0") }
            || is_c_whitespace(unsafe { *(*sp.cfp.cur_token).str_ref.array as u8 })
        {
            sp.cfp.cur_token = unsafe { sp.cfp.cur_token.add(1) };
        } else if unsafe { cf_token_is(&sp.cfp, b"struct\0") } {
            unsafe { sp_parse_struct(sp) };
        } else if unsafe { cf_token_is(&sp.cfp, b"sampler_state\0") } {
            unsafe { sp_parse_sampler_state(sp) };
        } else if unsafe { cf_token_is(&sp.cfp, b"{\0") } {
            unsafe {
                cf_adderror(
                    &mut sp.cfp,
                    c"Unexpected code segment".as_ptr(),
                    LEX_ERROR,
                    core::ptr::null(),
                    core::ptr::null(),
                    core::ptr::null(),
                );
                cf_pass_pair(&mut sp.cfp, b'{' as c_char, b'}' as c_char);
            }
        } else {
            unsafe { sp_parse_other(sp) };
        }
    }

    for i in 0..sp.cfp.error_list.errors.num {
        let item = unsafe { &*sp.cfp.error_list.errors.array.add(i) };
        if item.level == LEX_ERROR {
            return false;
        }
    }
    true
}

#[allow(dead_code)]
fn _keep_links() {
    let _ = bmemdup;
    let _ = brealloc;
    let _ = error_data_add;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_uniforms_structs_samplers_and_functions() {
        let mut sp = ShaderParser {
            cfp: CfParser {
                lex: crate::cf_lexer::CfLexer {
                    file: core::ptr::null_mut(),
                    base_lexer: Lexer {
                        text: core::ptr::null_mut(),
                        offset: core::ptr::null(),
                    },
                    reformatted: core::ptr::null_mut(),
                    write_offset: core::ptr::null_mut(),
                    tokens: DArray::empty(),
                    unexpected_eof: false,
                },
                pp: crate::cf_lexer::CfPreprocessor {
                    lex: core::ptr::null_mut(),
                    ed: core::ptr::null_mut(),
                    defines: DArray::empty(),
                    sys_include_dirs: DArray::empty(),
                    dependencies: DArray::empty(),
                    tokens: DArray::empty(),
                    ignore_state: false,
                },
                error_list: crate::lexer::ErrorData {
                    errors: ErrorDArray {
                        array: core::ptr::null_mut(),
                        num: 0,
                        capacity: 0,
                    },
                },
                cur_token: core::ptr::null_mut(),
            },
            params: DArray::empty(),
            structs: DArray::empty(),
            samplers: DArray::empty(),
            funcs: DArray::empty(),
        };

        let src = c"
            uniform float4x4 ViewProj;
            uniform float4 tint = {1.0, 0.5, 0.25, 1.0};
            sampler_state def_sampler {
                Filter = Linear;
                AddressU = Clamp;
                AddressV = Wrap;
            };
            struct VertData {
                float4 pos : POSITION;
                float2 uv : TEXCOORD0;
            };
            VertData VSMain(VertData v) {
                return v;
            }
        ";

        unsafe {
            cf_lexer_init(&mut sp.cfp.lex);
            cf_preprocessor_init(&mut sp.cfp.pp);
            assert!(shader_parse(&mut sp, src.as_ptr(), c"test.shader".as_ptr()));
            assert_eq!(sp.params.num, 2);
            assert_eq!(sp.samplers.num, 1);
            assert_eq!(sp.structs.num, 1);
            assert_eq!(sp.funcs.num, 1);

            let tint = &*sp.params.array.add(1);
            assert_eq!(tint.default_val.num, 4 * core::mem::size_of::<f32>());

            let mut info = GsSamplerInfo {
                filter: GsSampleFilter::Point,
                address_u: GsAddressMode::Clamp,
                address_v: GsAddressMode::Clamp,
                address_w: GsAddressMode::Clamp,
                max_anisotropy: 0,
                border_color: 0,
            };
            shader_sampler_convert(sp.samplers.array, &mut info);
            assert_eq!(info.filter, GsSampleFilter::Linear);
            assert_eq!(info.address_u, GsAddressMode::Clamp);
            assert_eq!(info.address_v, GsAddressMode::Wrap);

            assert_eq!(get_shader_param_type(c"float4x4".as_ptr()), GsShaderParamType::Matrix4x4);
            assert_eq!(get_shader_param_type(c"texture2d".as_ptr()), GsShaderParamType::Texture);

            for i in 0..sp.params.num {
                shader_var_free(&mut *sp.params.array.add(i));
            }
            for i in 0..sp.structs.num {
                shader_struct_free(&mut *sp.structs.array.add(i));
            }
            for i in 0..sp.samplers.num {
                shader_sampler_free(&mut *sp.samplers.array.add(i));
            }
            for i in 0..sp.funcs.num {
                shader_func_free(&mut *sp.funcs.array.add(i));
            }
            sp.params.free();
            sp.structs.free();
            sp.samplers.free();
            sp.funcs.free();
            cf_preprocessor_free(&mut sp.cfp.pp);
            cf_lexer_free(&mut sp.cfp.lex);
        }
    }
}
