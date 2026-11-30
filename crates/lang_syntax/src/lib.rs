//! Lexing and parsing. Turns source text into an [`ast::Module`].
//!
//! The lexer converts indentation into `Indent`, `Dedent` and `Newline` tokens (see
//! docs/03-compiler-architecture.md, "Layout algorithm"), so the parser is an ordinary
//! recursive-descent parser that never looks at whitespace.

pub mod ast;
mod lexer;
pub mod markup;
mod parser;
pub mod token;

pub use lexer::{lex, lex_fragment, lex_with_lambda_holes};
pub use parser::{parse, parse_with_css};
