use serde::Deserialize;
use settings::{FontStyleContent, FontWeightContent, HighlightStyleContent};
use strum::{EnumIter, IntoEnumIterator as _};
use theme::try_parse_color;

use crate::converter::to_theme_color;

#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum VsCodeTokenScope {
    One(String),
    Many(Vec<String>),
}

#[derive(Debug, Deserialize)]
pub struct VsCodeTokenColor {
    pub scope: Option<VsCodeTokenScope>,
    #[serde(default)]
    pub settings: VsCodeTokenColorSettings,
}

#[derive(Debug, Default, Deserialize)]
pub struct VsCodeTokenColorSettings {
    pub foreground: Option<String>,
    #[serde(rename = "fontStyle")]
    pub font_style: Option<String>,
}

pub fn convert_syntax(token_colors: &[VsCodeTokenColor]) -> Vec<(String, HighlightStyleContent)> {
    ZedSyntaxToken::iter()
        .filter_map(|syntax_token| {
            // As in VS Code, the color and the font style can come from different rules.
            let color = syntax_token.find_setting(token_colors, |settings| {
                settings
                    .foreground
                    .as_deref()
                    .and_then(|color| try_parse_color(color).ok())
            });
            let font_style =
                syntax_token.find_setting(token_colors, |settings| settings.font_style.as_deref());

            let highlight_style = HighlightStyleContent {
                color: color.map(to_theme_color),
                background_color: None,
                font_style: font_style.and_then(|style| {
                    if style.contains("italic") {
                        Some(FontStyleContent::Italic)
                    } else if style.contains("oblique") {
                        Some(FontStyleContent::Oblique)
                    } else {
                        None
                    }
                }),
                font_weight: font_style
                    .is_some_and(|style| style.contains("bold"))
                    .then_some(FontWeightContent::BOLD),
            };
            (!highlight_style.is_empty()).then(|| (syntax_token.to_string(), highlight_style))
        })
        .collect()
}

#[derive(Debug, PartialEq, Copy, Clone, EnumIter)]
pub enum ZedSyntaxToken {
    Attribute,
    Boolean,
    Comment,
    CommentDoc,
    Constant,
    Constructor,
    Embedded,
    Emphasis,
    EmphasisStrong,
    Enum,
    Function,
    Hint,
    Keyword,
    Label,
    LinkText,
    LinkUri,
    Number,
    Operator,
    Predictive,
    Preproc,
    Primary,
    Property,
    Punctuation,
    PunctuationBracket,
    PunctuationDelimiter,
    PunctuationListMarker,
    PunctuationSpecial,
    String,
    StringEscape,
    StringRegex,
    StringSpecial,
    StringSpecialSymbol,
    Tag,
    TextLiteral,
    Title,
    Type,
    Variable,
    VariableSpecial,
    Variant,
}

impl std::fmt::Display for ZedSyntaxToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}",
            match self {
                ZedSyntaxToken::Attribute => "attribute",
                ZedSyntaxToken::Boolean => "boolean",
                ZedSyntaxToken::Comment => "comment",
                ZedSyntaxToken::CommentDoc => "comment.doc",
                ZedSyntaxToken::Constant => "constant",
                ZedSyntaxToken::Constructor => "constructor",
                ZedSyntaxToken::Embedded => "embedded",
                ZedSyntaxToken::Emphasis => "emphasis",
                ZedSyntaxToken::EmphasisStrong => "emphasis.strong",
                ZedSyntaxToken::Enum => "enum",
                ZedSyntaxToken::Function => "function",
                ZedSyntaxToken::Hint => "hint",
                ZedSyntaxToken::Keyword => "keyword",
                ZedSyntaxToken::Label => "label",
                ZedSyntaxToken::LinkText => "link_text",
                ZedSyntaxToken::LinkUri => "link_uri",
                ZedSyntaxToken::Number => "number",
                ZedSyntaxToken::Operator => "operator",
                ZedSyntaxToken::Predictive => "predictive",
                ZedSyntaxToken::Preproc => "preproc",
                ZedSyntaxToken::Primary => "primary",
                ZedSyntaxToken::Property => "property",
                ZedSyntaxToken::Punctuation => "punctuation",
                ZedSyntaxToken::PunctuationBracket => "punctuation.bracket",
                ZedSyntaxToken::PunctuationDelimiter => "punctuation.delimiter",
                ZedSyntaxToken::PunctuationListMarker => "punctuation.list_marker",
                ZedSyntaxToken::PunctuationSpecial => "punctuation.special",
                ZedSyntaxToken::String => "string",
                ZedSyntaxToken::StringEscape => "string.escape",
                ZedSyntaxToken::StringRegex => "string.regex",
                ZedSyntaxToken::StringSpecial => "string.special",
                ZedSyntaxToken::StringSpecialSymbol => "string.special.symbol",
                ZedSyntaxToken::Tag => "tag",
                ZedSyntaxToken::TextLiteral => "text.literal",
                ZedSyntaxToken::Title => "title",
                ZedSyntaxToken::Type => "type",
                ZedSyntaxToken::Variable => "variable",
                ZedSyntaxToken::VariableSpecial => "variable.special",
                ZedSyntaxToken::Variant => "variant",
            }
        )
    }
}

impl ZedSyntaxToken {
    /// The setting of the rule that fits this token best, or else one of its fallbacks.
    fn find_setting<'a, T>(
        &self,
        token_colors: &'a [VsCodeTokenColor],
        setting: impl Fn(&'a VsCodeTokenColorSettings) -> Option<T>,
    ) -> Option<T> {
        std::iter::once(self)
            .chain(self.fallbacks())
            .find_map(|token| {
                token_colors
                    .iter()
                    .filter_map(|token_color| {
                        let rank = token.rank_match(token_color);
                        (rank > 0).then_some((rank, setting(&token_color.settings)?))
                    })
                    // Of rules that fit equally well, the last one counts, as in VS Code.
                    .max_by_key(|(rank, _)| *rank)
                    .map(|(_, setting)| setting)
            })
    }

    fn rank_match(&self, token_color: &VsCodeTokenColor) -> usize {
        let candidate_scopes = match &token_color.scope {
            None => return 0,
            Some(VsCodeTokenScope::One(scope)) => std::slice::from_ref(scope),
            Some(VsCodeTokenScope::Many(scopes)) => scopes.as_slice(),
        }
        .iter()
        .flat_map(|scope| scope.split(','))
        .map(|scope| scope.trim())
        .collect::<Vec<_>>();

        // The scopes are in the order of how well they describe the token.
        let scopes_to_match = self.to_vscode();
        scopes_to_match
            .iter()
            .position(|scope| candidate_scopes.contains(scope))
            .map_or(0, |index| scopes_to_match.len() - index)
    }

    pub fn fallbacks(&self) -> &[Self] {
        match self {
            ZedSyntaxToken::CommentDoc => &[ZedSyntaxToken::Comment],
            ZedSyntaxToken::Number => &[ZedSyntaxToken::Constant],
            ZedSyntaxToken::VariableSpecial => &[ZedSyntaxToken::Variable],
            ZedSyntaxToken::PunctuationBracket
            | ZedSyntaxToken::PunctuationDelimiter
            | ZedSyntaxToken::PunctuationListMarker
            | ZedSyntaxToken::PunctuationSpecial => &[ZedSyntaxToken::Punctuation],
            ZedSyntaxToken::StringEscape
            | ZedSyntaxToken::StringRegex
            | ZedSyntaxToken::StringSpecial
            | ZedSyntaxToken::StringSpecialSymbol => &[ZedSyntaxToken::String],
            _ => &[],
        }
    }

    fn to_vscode(self) -> Vec<&'static str> {
        match self {
            ZedSyntaxToken::Attribute => vec![
                "entity.other.attribute-name",
                "entity.other.attribute-name.html",
                "entity.other.attribute",
            ],
            ZedSyntaxToken::Boolean => {
                vec!["constant.language.boolean", "constant.language", "constant"]
            }
            ZedSyntaxToken::Comment => vec![
                "comment",
                "comment.line",
                "comment.block",
                "punctuation.definition.comment",
            ],
            ZedSyntaxToken::CommentDoc => vec!["comment.block.documentation"],
            ZedSyntaxToken::Constant => vec![
                "constant",
                "variable.other.constant",
                "constant.language",
                "constant.other",
                "constant.character",
            ],
            ZedSyntaxToken::Constructor => vec![
                "entity.name.function.definition.special.constructor",
                "entity.name.type.class",
                "entity.name.class",
                "entity.name.type",
                "support.class",
                "entity.name.function",
            ],
            ZedSyntaxToken::Embedded => vec!["meta.embedded"],
            ZedSyntaxToken::Emphasis => vec!["markup.italic"],
            ZedSyntaxToken::EmphasisStrong => vec![
                "markup.bold",
                "markup.italic markup.bold",
                "markup.bold markup.italic",
            ],
            ZedSyntaxToken::Enum => vec![
                "support.type.enum",
                "entity.name.type.enum",
                "entity.name.type",
            ],
            ZedSyntaxToken::Function => vec![
                "entity.name.function",
                "support.function",
                "meta.function-call",
                "entity.function",
                "variable.function",
            ],
            ZedSyntaxToken::Hint => vec![],
            ZedSyntaxToken::Keyword => vec![
                "keyword",
                "keyword.control",
                "storage",
                "storage.type",
                "keyword.other",
            ],
            ZedSyntaxToken::Label => vec!["entity.name.label", "label", "entity.name"],
            ZedSyntaxToken::LinkText => vec![
                "string.other.link",
                "markup.underline.link",
                "markup.underline",
            ],
            ZedSyntaxToken::LinkUri => vec![
                "markup.underline.link",
                "string.other.link",
                "markup.underline",
            ],
            ZedSyntaxToken::Number => vec!["constant.numeric", "number"],
            ZedSyntaxToken::Operator => vec!["keyword.operator", "operator"],
            ZedSyntaxToken::Predictive => vec![],
            ZedSyntaxToken::Preproc => vec![
                "meta.preprocessor",
                "preproc",
                "punctuation.definition.preprocessor",
                "keyword.control",
            ],
            ZedSyntaxToken::Primary => vec![],
            ZedSyntaxToken::Property => vec![
                "variable.other.property",
                "support.type.property-name",
                "support.type.property-name.json",
                "variable.object.property",
                "meta.object-literal.key",
                "support.variable.property",
                "variable.other.object.property",
                "variable.other.field",
                "variable.member",
                "variable.other",
            ],
            ZedSyntaxToken::Punctuation => vec![
                "punctuation",
                "meta.brace",
                "punctuation.section",
                "punctuation.separator",
                "punctuation.definition.tag",
            ],
            ZedSyntaxToken::PunctuationBracket => vec![
                "punctuation.bracket",
                "meta.brace",
                "punctuation.section",
                "punctuation.definition.block",
            ],
            ZedSyntaxToken::PunctuationDelimiter => vec![
                "punctuation.delimiter",
                "punctuation.separator",
                "punctuation.terminator",
            ],
            ZedSyntaxToken::PunctuationListMarker => vec![
                "punctuation.definition.list.begin.markdown",
                "beginning.punctuation.definition.list.markdown",
                "markup.list punctuation.definition.list.begin",
                "markup.list",
            ],
            ZedSyntaxToken::PunctuationSpecial => vec![
                "punctuation.special",
                "punctuation.definition.template-expression",
                "punctuation.definition.template-expression.begin",
                "punctuation.section.embedded",
            ],
            ZedSyntaxToken::String => vec!["string", "string.quoted", "string.quoted.double"],
            ZedSyntaxToken::StringEscape => vec![
                "constant.character.escape",
                "string.escape",
                "constant.character",
            ],
            ZedSyntaxToken::StringRegex => vec!["string.regexp", "string.regex"],
            ZedSyntaxToken::StringSpecial => vec!["string.special", "constant.other.symbol"],
            ZedSyntaxToken::StringSpecialSymbol => {
                vec!["string.special.symbol", "constant.other.symbol"]
            }
            ZedSyntaxToken::Tag => vec!["entity.name.tag", "tag", "meta.tag", "meta.tag.sgml"],
            ZedSyntaxToken::TextLiteral => {
                vec!["markup.inline.raw", "markup.raw", "text.literal", "string"]
            }
            ZedSyntaxToken::Title => vec!["markup.heading", "entity.name.section", "title"],
            ZedSyntaxToken::Type => vec![
                "entity.name.type",
                "support.type",
                "support.class",
                "entity.name.class",
                "entity.name.type.class",
                "entity.other.inherited-class",
                "support.type.primitive",
                "keyword.type",
                "storage.type",
            ],
            ZedSyntaxToken::Variable => vec![
                "variable",
                "variable.other",
                "variable.other.readwrite",
                "variable.parameter",
            ],
            ZedSyntaxToken::VariableSpecial => vec![
                "variable.language",
                "variable.language.this",
                "variable.special",
            ],
            ZedSyntaxToken::Variant => vec![
                "variable.other.enummember",
                "variant",
                "variable.other.constant",
            ],
        }
    }
}
