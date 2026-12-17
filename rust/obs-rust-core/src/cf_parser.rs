//! C-family parser error & brace-pair helpers replacing `libobs/util/cf-parser.c`.

use core::ffi::{c_char, c_int};

use crate::cf_lexer::{CfLexer, CfPreprocessor, CfToken, CfTokenType};
use crate::dstr::{Dstr, dstr_free_inline, dstr_init_empty, dstr_safe_printf};
use crate::lexer::{ErrorData, error_data_add, lexer_getstroffset};

#[repr(C)]
pub struct CfParser {
    pub lex: CfLexer,
    pub pp: CfPreprocessor,
    pub error_list: ErrorData,
    pub cur_token: *mut CfToken,
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn cf_adderror(
    p: *mut CfParser,
    error: *const c_char,
    level: c_int,
    val1: *const c_char,
    val2: *const c_char,
    val3: *const c_char,
) {
    if p.is_null() || error.is_null() {
        return;
    }
    let parser = unsafe { &mut *p };
    let cur = parser.cur_token;
    if cur.is_null() {
        return;
    }
    let mut row = 0u32;
    let mut col = 0u32;
    unsafe {
        let lex_ptr = (*cur).lex;
        lexer_getstroffset(&(*lex_ptr).base_lexer, (*cur).unmerged_str.array, &mut row, &mut col);

        if val1.is_null() && val2.is_null() && val3.is_null() {
            error_data_add(&mut parser.error_list, (*lex_ptr).file, row, col, error, level);
        } else {
            let mut formatted = Dstr {
                array: core::ptr::null_mut(),
                len: 0,
                capacity: 0,
            };
            dstr_init_empty(&mut formatted);
            dstr_safe_printf(&mut formatted, error, val1, val2, val3, core::ptr::null());
            error_data_add(
                &mut parser.error_list,
                (*lex_ptr).file,
                row,
                col,
                formatted.array,
                level,
            );
            dstr_free_inline(&mut formatted);
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn cf_pass_pair(p: *mut CfParser, in_ch: c_char, out_ch: c_char) -> bool {
    if p.is_null() {
        return false;
    }
    let parser = unsafe { &mut *p };
    let cur = parser.cur_token;
    if cur.is_null() {
        return false;
    }
    if unsafe {
        (*cur).token_type != CfTokenType::Other || *(*cur).str_ref.array != in_ch
    } {
        return unsafe { (*cur).token_type != CfTokenType::None };
    }

    parser.cur_token = unsafe { parser.cur_token.add(1) };

    while unsafe { (*parser.cur_token).token_type != CfTokenType::None } {
        let ch = unsafe { *(*parser.cur_token).str_ref.array };
        if ch == in_ch {
            if !unsafe { cf_pass_pair(p, in_ch, out_ch) } {
                break;
            }
            continue;
        } else if ch == out_ch {
            parser.cur_token = unsafe { parser.cur_token.add(1) };
            return true;
        }
        parser.cur_token = unsafe { parser.cur_token.add(1) };
    }

    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cf_lexer::{DArray, cf_lexer_free, cf_lexer_init, cf_lexer_lex, cf_preprocess, cf_preprocessor_free, cf_preprocessor_init};
    use crate::lexer::{ErrorDArray, Lexer};

    #[test]
    fn pass_pair_skips_nested_braces() {
        let mut parser = CfParser {
            lex: CfLexer {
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
            pp: CfPreprocessor {
                lex: core::ptr::null_mut(),
                ed: core::ptr::null_mut(),
                defines: DArray::empty(),
                sys_include_dirs: DArray::empty(),
                dependencies: DArray::empty(),
                tokens: DArray::empty(),
                ignore_state: false,
            },
            error_list: ErrorData {
                errors: ErrorDArray {
                    array: core::ptr::null_mut(),
                    num: 0,
                    capacity: 0,
                },
            },
            cur_token: core::ptr::null_mut(),
        };

        let code = c"{ a { b } c } done";
        unsafe {
            cf_lexer_init(&mut parser.lex);
            cf_preprocessor_init(&mut parser.pp);
            assert!(cf_lexer_lex(&mut parser.lex, code.as_ptr(), c"pair.effect".as_ptr()));
            assert!(cf_preprocess(&mut parser.pp, &mut parser.lex, &mut parser.error_list));
            parser.cur_token = parser.pp.tokens.array;
            assert!(cf_pass_pair(&mut parser, b'{' as c_char, b'}' as c_char));
            // Next non-space token should be "done"
            while (*parser.cur_token).token_type == CfTokenType::SpaceTab {
                parser.cur_token = parser.cur_token.add(1);
            }
            assert_eq!((*parser.cur_token).token_type, CfTokenType::Name);
            cf_preprocessor_free(&mut parser.pp);
            cf_lexer_free(&mut parser.lex);
        }
    }
}
