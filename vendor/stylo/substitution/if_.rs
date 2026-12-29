/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! sarko patch: the `if()` substitution function.
//! https://drafts.csswg.org/css-values-5/#if-notation

use super::{ArbitraryDeclarationValue, Substitution, SubstitutionParserContext, SubstitutionReplacementContext, VarFunction};
use crate::custom_properties::{Name, VariableValue};
use crate::derives::*;
use crate::media_queries::MediaList;
use crate::parser::ParserContext;
use crate::properties_and_values::value::ComputedValue as ComputedRegisteredValue;
use crate::queries::condition::{StyleFeature, StyleQuery};
use crate::stylesheets::supports_rule::parse_condition_or_declaration;
use crate::stylesheets::{CssRuleType, CustomMediaEvaluator};
use cssparser::{Delimiter, Parser, Token};
use selectors::kleene_value::KleeneValue;
use servo_arc::Arc;
use style_traits::{ParseError, StyleParseErrorKind};

/// One `condition: value` branch of an `if()`.
#[derive(Clone, Debug, MallocSizeOf, PartialEq, ToShmem)]
pub struct IfBranch {
    /// The condition, or `None` for `else`.
    pub condition: Option<ArbitraryDeclarationValue>,
    /// The value taken when the condition holds.
    pub value: ArbitraryDeclarationValue,
}

/// An `if()` function.
#[derive(Clone, Debug, MallocSizeOf, PartialEq, ToShmem)]
pub struct IfFunction {
    /// The branches in source order.
    pub branches: Vec<IfBranch>,
}

impl IfFunction {
    /// Parses `[ <condition> : <value>? ; ]* <condition> : <value>? ;?`.
    pub fn parse(
        input: &mut Parser,
        context: &mut SubstitutionParserContext,
    ) -> Result<Self, ParseError> {
        let invalid = || ParseError::custom(StyleParseErrorKind::UnspecifiedError);
        let mut branches = Vec::new();
        loop {
            input.skip_whitespace();
            let is_else = input
                .try_parse(|i| -> Result<(), ParseError> {
                    i.expect_ident_matching("else")?;
                    i.expect_colon()?;
                    Ok(())
                })
                .is_ok();
            let condition = if is_else {
                None
            } else {
                context.stop_at_colon = true;
                let condition =
                    ArbitraryDeclarationValue::parse_internal(input, context, Delimiter::None)?;
                context.stop_at_colon = false;
                if condition.is_empty() {
                    return Err(invalid());
                }
                input.expect_colon()?;
                Some(condition)
            };
            input.skip_whitespace();
            let value = ArbitraryDeclarationValue::parse_internal(input, context, Delimiter::None)?;
            branches.push(IfBranch { condition, value });
            if input.is_exhausted() {
                break;
            }
            input.expect_semicolon()?;
            input.skip_whitespace();
            if input.is_exhausted() {
                break;
            }
        }
        Ok(Self { branches })
    }

    /// The value of the first branch whose condition holds, else nothing.
    pub fn replace<'a>(
        &'a self,
        source: &'a VariableValue,
        context: &mut SubstitutionReplacementContext<'a, '_, '_, '_>,
    ) -> Result<Substitution<'a>, ()> {
        // attr() taint of every condition that was looked at carries over to the result.
        let mut tainted = false;
        for branch in &self.branches {
            if let Some(ref condition) = branch.condition {
                if !self.holds(condition, source, context, &mut tainted) {
                    continue;
                }
            }
            let mut result = context.substitute_declaration_value(&branch.value, source)?;
            result.attr_tainted |= tainted;
            return Ok(result);
        }
        Ok(Substitution::default())
    }

    /// Whether `condition` is true for the element.
    pub(crate) fn holds<'a>(
        &self,
        condition: &'a ArbitraryDeclarationValue,
        source: &'a VariableValue,
        context: &mut SubstitutionReplacementContext<'a, '_, '_, '_>,
        tainted: &mut bool,
    ) -> bool {
        let Ok(text) = context.substitute_declaration_value(condition, source) else {
            return false;
        };
        *tainted |= text.attr_tainted;
        for name in self.style_names(condition, source, context) {
            let registration = context.stylist.get_custom_property_registration(&name);
            *tainted |= context
                .substitution_functions
                .get_var(registration, &name)
                .is_some_and(|v| v.attr_tainted);
        }
        let text = text.css.into_owned();
        Parser::new(&text)
            .parse_entirely(|i| boolean(i, context, &source.url_data))
            .is_ok_and(|v| v.to_bool(false))
    }

    /// The custom properties `condition`'s style() queries read.
    pub(crate) fn style_names<'a>(
        &self,
        condition: &'a ArbitraryDeclarationValue,
        source: &'a VariableValue,
        context: &mut SubstitutionReplacementContext<'a, '_, '_, '_>,
    ) -> Vec<Name> {
        let mut names = Vec::new();
        let Ok(text) = context.substitute_declaration_value(condition, source) else {
            return names;
        };
        let text = text.css.into_owned();
        let parser_context = context.parser_context(&source.url_data);
        collect_names(&mut Parser::new(&text), &parser_context, &mut names);
        names
    }

    /// Calls `f` for each arbitrary declaration value nested in the function.
    pub fn for_each_unparsed_value<F>(&self, mut f: F)
    where
        F: FnMut(&ArbitraryDeclarationValue),
    {
        for branch in &self.branches {
            if let Some(ref condition) = branch.condition {
                f(condition);
            }
            f(&branch.value);
        }
    }
}

fn collect_names(input: &mut Parser, context: &ParserContext, names: &mut Vec<Name>) {
    while let Ok(token) = input.next() {
        let style = match *token {
            Token::Function(ref f) => f.eq_ignore_ascii_case("style"),
            Token::ParenthesisBlock => false,
            _ => continue,
        };
        let _ = input.parse_nested_block(|i| -> Result<(), ParseError> {
            if style {
                if let Ok(query) = StyleQuery::parse_for_if(context, i) {
                    query.evaluate_for_if(&mut |f| {
                        match f {
                            StyleFeature::Plain(plain) => names.push(plain.name().clone()),
                            StyleFeature::Range(range) => names.extend(range.custom_names()),
                        }
                        KleeneValue::Unknown
                    });
                }
                while i.next().is_ok() {}
            } else {
                collect_names(i, context, names);
            }
            Ok(())
        });
    }
}

/// `<boolean-expr[ <if-test> ]>`.
fn boolean<'a>(
    input: &mut Parser,
    context: &mut SubstitutionReplacementContext<'a, '_, '_, '_>,
    url_data: &crate::stylesheets::UrlExtraData,
) -> Result<KleeneValue, ParseError> {
    if input.try_parse(|i| i.expect_ident_matching("not")).is_ok() {
        return Ok(!test(input, context, url_data)?);
    }
    let mut result = test(input, context, url_data)?;
    let mut operator = None;
    while !input.is_exhausted() {
        let ident = input.expect_ident()?;
        let and = if ident.eq_ignore_ascii_case("and") {
            true
        } else if ident.eq_ignore_ascii_case("or") {
            false
        } else {
            return Err(ParseError::custom(StyleParseErrorKind::UnspecifiedError));
        };
        if operator.is_some_and(|o| o != and) {
            return Err(ParseError::custom(StyleParseErrorKind::UnspecifiedError));
        }
        operator = Some(and);
        let next = test(input, context, url_data)?;
        result = if and {
            KleeneValue::any_false([result, next].iter(), |v| *v)
        } else {
            KleeneValue::any([result, next].iter(), |v| *v)
        };
    }
    Ok(result)
}

/// `style()`, `media()`, `supports()` or a parenthesized expression.
fn test<'a>(
    input: &mut Parser,
    context: &mut SubstitutionReplacementContext<'a, '_, '_, '_>,
    url_data: &crate::stylesheets::UrlExtraData,
) -> Result<KleeneValue, ParseError> {
    let function = match *input.next()? {
        Token::Function(ref f) => Some(f.as_ref().to_ascii_lowercase()),
        Token::ParenthesisBlock => None,
        _ => return Err(ParseError::unexpected_token()),
    };
    input.parse_nested_block(|input| {
        let Some(function) = function else {
            return boolean(input, context, url_data);
        };
        input.skip_whitespace();
        let start = input.position();
        while input.next().is_ok() {}
        let args = input.slice_from(start).trim();
        Ok(match &*function {
            "style" => style(args, context, url_data),
            "media" => media(args, context, url_data),
            "supports" => supports(args, context, url_data),
            _ => KleeneValue::Unknown,
        })
    })
}

fn style<'a>(
    args: &str,
    context: &mut SubstitutionReplacementContext<'a, '_, '_, '_>,
    url_data: &crate::stylesheets::UrlExtraData,
) -> KleeneValue {
    let parser_context = context.parser_context(url_data);
    let Ok(query) =
        Parser::new(args).parse_entirely(|i| StyleQuery::parse_for_if(&parser_context, i))
    else {
        return KleeneValue::Unknown;
    };
    query.evaluate_for_if(&mut |feature| {
        let feature = match feature {
            StyleFeature::Plain(plain) => plain,
            StyleFeature::Range(range) => {
                return range.evaluate_on(
                    context.computed_context,
                    context.attribute_tracker,
                    Some(context.substitution_functions),
                );
            },
        };
        let name = feature.name();
        let registration = context.stylist.get_custom_property_registration(name);
        let functions = context.substitution_functions;
        let current = match functions.get_var(registration, name) {
            // Not resolved yet (a prioritary property in the middle of resolution).
            Some(v) if v.as_universal().is_some_and(|u| u.has_references()) => {
                VarFunction::resolve_custom_property(name, context).map(|s| {
                    ComputedRegisteredValue::universal(Arc::new(VariableValue::new(
                        s.css.into_owned(),
                        url_data,
                        s.first_token_type,
                        s.last_token_type,
                    )))
                })
            },
            v => v.cloned(),
        };
        KleeneValue::from(feature.matches_element(
            current.as_ref(),
            registration,
            context.computed_context,
        ))
    })
}

fn media<'a>(
    args: &str,
    context: &mut SubstitutionReplacementContext<'a, '_, '_, '_>,
    url_data: &crate::stylesheets::UrlExtraData,
) -> KleeneValue {
    let lower = args.to_ascii_lowercase();
    let is_query = lower.starts_with('(')
        || ["not", "only", "all", "screen", "print"]
            .iter()
            .any(|k| lower.starts_with(k));
    let query = if is_query {
        args.to_owned()
    } else {
        format!("({args})")
    };
    let mut parser_context = context.parser_context(url_data);
    let list = MediaList::parse(&mut parser_context, &mut Parser::new(&query));
    // A new viewport size has to restyle the element, as with viewport units.
    context
        .computed_context
        .builder
        .add_flags(crate::computed_value_flags::ComputedValueFlags::USES_VIEWPORT_UNITS);
    KleeneValue::from(list.evaluate(
        context.computed_context.device(),
        context.computed_context.quirks_mode,
        &mut CustomMediaEvaluator::none(),
    ))
}

fn supports<'a>(
    args: &str,
    context: &mut SubstitutionReplacementContext<'a, '_, '_, '_>,
    url_data: &crate::stylesheets::UrlExtraData,
) -> KleeneValue {
    let Ok(condition) = Parser::new(args).parse_entirely(parse_condition_or_declaration) else {
        return KleeneValue::Unknown;
    };
    let mut parser_context = context.parser_context(url_data);
    parser_context
        .nesting_context
        .rule_types
        .insert(CssRuleType::Style);
    KleeneValue::from(condition.eval(&mut parser_context))
}
