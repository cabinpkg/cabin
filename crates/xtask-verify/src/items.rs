//! Guard only leaf modules of free functions. Verus's own parser reads the
//! contracts, including those on ordinary Rust outside a `verus!` block.

use anyhow::{Context as _, Result, bail, ensure};
use verus_syn::punctuated::Punctuated;
use verus_syn::visit::Visit;
use verus_syn::{Attribute, File, FnMode, Item, Meta, SignatureSpec, SignatureSpecAttr, Token};

// Accept only a flag required on its own or as a direct conjunct.
fn cfg(attr: &Attribute, name: &str) -> bool {
    if !attr.path().is_ident("cfg") {
        return false;
    }
    let flag = |meta: &Meta| matches!(meta, Meta::Path(p) if p.is_ident(name));
    match attr.parse_args::<Meta>() {
        Ok(Meta::List(list)) if list.path.is_ident("all") => list
            .parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)
            .is_ok_and(|terms| terms.iter().any(flag)),
        Ok(meta) => flag(&meta),
        Err(_) => false,
    }
}

fn check_attrs<'a>(attrs: impl IntoIterator<Item = &'a Attribute>) -> Result<()> {
    for attr in attrs {
        let name = attr
            .path()
            .segments
            .iter()
            .map(|s| s.ident.to_string())
            .collect::<Vec<_>>()
            .join("::");
        ensure!(
            crate::coverage::attribute(&name, matches!(attr.meta, Meta::Path(_))),
            "unsupported attribute `{name}` in guarded verification scope"
        );
    }
    Ok(())
}

/// Check the declarations too. A trust mark on an ancestor affects every
/// item below it, even items that still appear in the verifier's report.
pub fn declaration(source: &str, name: &str, leaf: bool) -> Result<()> {
    let file = verus_syn::parse_file(source)?;
    check_attrs(&file.attrs)?;
    let module = file
        .items
        .iter()
        .find_map(|item| match item {
            Item::Mod(module) if module.ident == name && module.content.is_none() => Some(module),
            _ => None,
        })
        .with_context(|| format!("missing module declaration for `{name}`"))?;
    check_attrs(&module.attrs)?;
    ensure!(
        !leaf
            || module
                .attrs
                .iter()
                .any(|attr| attr.path().segments.last().unwrap().ident == "verus_verify"),
        "guarded module `{name}` needs #[verus_verify]"
    );
    Ok(())
}

fn has_postcondition(spec: &SignatureSpec) -> bool {
    let unconditional = |clauses: &verus_syn::Specification| {
        clauses
            .exprs
            .iter()
            .filter(|expr| {
                let mut unsupported = Unsupported(false);
                unsupported.visit_expr(expr);
                !unsupported.0
            })
            .count()
    };
    crate::coverage::postcondition(
        spec.ensures
            .as_ref()
            .is_some_and(|e| e.attrs.iter().any(conditional)),
        spec.ensures.as_ref().map_or(0, |e| unconditional(&e.exprs)),
        spec.returns.as_ref().map_or(0, |r| unconditional(&r.exprs)),
    )
}

fn conditional(attr: &Attribute) -> bool {
    attr.path().is_ident("cfg") || attr.path().is_ident("cfg_attr")
}

// Keep the same signatures and statements in both builds, and all
// executable functions at module scope where we can match their names.
struct Unsupported(bool);

impl Visit<'_> for Unsupported {
    // has_postcondition checks each clause separately.
    fn visit_signature_spec(&mut self, _: &SignatureSpec) {}

    fn visit_attribute(&mut self, attr: &Attribute) {
        self.0 |= conditional(attr);
    }

    fn visit_macro(&mut self, mac: &verus_syn::Macro) {
        let name = &mac.path.segments.last().unwrap().ident;
        self.0 |= name == "verus" || name == "cfg" || name == "include";
    }

    fn visit_item(&mut self, item: &Item) {
        match item {
            Item::Fn(f)
                if matches!(
                    f.sig.mode,
                    FnMode::Proof(_) | FnMode::Spec(_) | FnMode::SpecChecked(_)
                ) =>
            {
                self.0 |= check_attrs(&f.attrs).is_err();
                self.visit_block(&f.block);
            }
            Item::Fn(_) | Item::Impl(_) | Item::Mod(_) | Item::Trait(_) => self.0 = true,
            _ => verus_syn::visit::visit_item(self, item),
        }
    }
}

pub fn functions(module: &str, source: &str) -> Result<Vec<String>> {
    let mut names = Vec::new();
    collect(module, verus_syn::parse_file(source)?, false, &mut names)?;
    ensure!(!names.is_empty(), "no executable functions in `{module}`");
    Ok(names)
}

fn collect(module: &str, file: File, proof_only: bool, names: &mut Vec<String>) -> Result<()> {
    check_attrs(&file.attrs)?;
    for item in file.items {
        let attrs = match &item {
            Item::Fn(f) => &f.attrs,
            Item::Macro(m) => &m.attrs,
            Item::Mod(m) => &m.attrs,
            Item::Const(c) => &c.attrs,
            Item::Type(t) => &t.attrs,
            Item::Struct(s) => &s.attrs,
            Item::Enum(e) => &e.attrs,
            Item::BroadcastUse(u) => &u.attrs,
            Item::BroadcastGroup(g) => &g.attrs,
            Item::Use(u) => &u.attrs,
            Item::Impl(i) => &i.attrs,
            Item::Static(s) => &s.attrs,
            Item::Trait(t) => &t.attrs,
            Item::TraitAlias(t) => &t.attrs,
            Item::ExternCrate(e) => &e.attrs,
            Item::ForeignMod(m) => &m.attrs,
            Item::Union(u) => &u.attrs,
            _ => bail!("unsupported item in `{module}`: guarded modules require free functions"),
        };
        if attrs
            .iter()
            .any(|a| cfg(a, "test") || a.path().is_ident("test"))
        {
            continue;
        }
        let proof_only = proof_only || attrs.iter().any(|a| cfg(a, "verus_only"));
        check_attrs(attrs.iter().filter(|a| !cfg(a, "verus_only")))?;
        match item {
            Item::Fn(f) => {
                let name = format!("{module}::{}", f.sig.ident);
                let mut unsupported = Unsupported(false);
                unsupported.visit_signature(&f.sig);
                unsupported.visit_block(&f.block);
                ensure!(
                    !unsupported.0,
                    "conditional code or nested definition in `{name}`"
                );
                if matches!(f.sig.mode, FnMode::Default | FnMode::Exec(_)) {
                    ensure!(!proof_only, "executable `{name}` is verification-only");
                    let mut contracted = has_postcondition(&f.sig.spec);
                    for attr in &f.attrs {
                        if attr.path().segments.last().unwrap().ident == "verus_spec" {
                            contracted |=
                                has_postcondition(&attr.parse_args::<SignatureSpecAttr>()?.spec);
                        }
                    }
                    ensure!(
                        contracted,
                        "`{name}` needs a postcondition (ensures or returns)"
                    );
                    names.push(name);
                }
            }
            Item::Macro(m) if m.mac.path.segments.last().unwrap().ident == "verus" => {
                collect(module, m.mac.parse_body()?, proof_only, names)?;
            }
            Item::Use(_)
            | Item::Const(_)
            | Item::Struct(_)
            | Item::Enum(_)
            | Item::Type(_)
            | Item::BroadcastUse(_)
            | Item::BroadcastGroup(_) => {}
            _ => bail!("unsupported item in `{module}`: guarded modules require free functions"),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHECKED: &str = r"
        verus! {
            spec fn allowed(n: u8) -> bool { n > 0 }
            fn decide(n: u8) -> (r: bool) ensures r == allowed(n) { n > 0 }
        }
    ";

    #[test]
    fn helpers_on_either_side_of_the_macro_need_postconditions() {
        for helper in [
            "fn helper() -> bool { true }",
            "verus! { fn helper() -> bool { true } }",
            "#[verus_spec(requires x > 0)] fn helper(x: u8) -> bool { true }",
            "#[verus_spec(returns)] fn helper(x: u8) -> u8 { x }",
            "#[verus_spec(r => ensures #[cfg(test)] r)] fn helper(x: bool) -> bool { x }",
            "#[verus_spec(returns x)] fn helper(x: bool) -> bool { #[cfg(not(verus_only))] let x = !x; x }",
            "#[verus_spec(returns (x > 0))] fn helper(#[cfg(verus_only)] x: u8, #[cfg(not(verus_only))] x: i8) -> bool { x != 0 }",
            "#[verus_spec(returns true)] fn helper() -> bool { cfg!(verus_only) }",
            "verus! { fn helper(x: bool) -> bool returns #[cfg(test)] x { x } }",
            "#[verus_spec(returns x)] fn helper(x: u8) -> u8 { fn inner() {} x }",
            "#[verus_spec(returns x)] fn helper(x: u8) -> u8 { verus! { fn inner() {} } x }",
            "#[verus_spec(returns x)] fn helper(x: u8) -> u8 { vstd::prelude::verus! { fn inner() {} } x }",
        ] {
            let err = functions("a", &format!("{CHECKED}{helper}")).unwrap_err();
            assert!(err.to_string().contains("a::helper"), "{err}");
        }

        let source = format!(
            "{CHECKED}{}",
            r#"
            #[verus_spec(r => ensures r == (x > 0), #[cfg(test)] r)]
            fn helper(x: u8) -> bool { x > 0 }
            #[cfg(test)]
            mod tests { fn boundary() { std::fs::read("input").unwrap(); } }
            #[test] fn standalone() {}
            #[cfg(test)] const INPUT: u8 = 7;
            #[cfg(test)] struct Fixture;
            #[cfg(test)] impl Fixture { fn test_helper() {} }
            #[cfg(test)] static COUNT: u8 = 1;
            #[cfg(all(test, unix))] mod unix_tests { fn fixture() {} }
            #[cfg(verus_only)] verus! { proof fn lemma() ensures 1 == 1 {} }
        "#
        );
        assert_eq!(functions("a", &source).unwrap(), ["a::decide", "a::helper"]);
        let nested =
            "vstd::prelude::verus! { fn outer(x: u8) -> u8 returns x { proof fn lemma() {} x } }";
        assert_eq!(functions("a", nested).unwrap(), ["a::outer"]);
    }

    #[test]
    fn scope_cannot_be_removed_or_trusted() {
        declaration("#[verus_verify] mod a;", "a", true).unwrap();
        assert!(declaration("mod a;", "a", true).is_err());
        assert!(declaration("#[rust_analyzer::verus_verify] mod a;", "a", true).is_err());
        for extra in [
            "#[cfg(any(test, unix))] fn helper() {}",
            "#[rust_analyzer::verus_spec(returns 1)] fn helper(x: u8) -> u8 { x }",
            "#[cfg(verus_only)] verus! { fn helper() -> u8 returns 1 { 1 } }",
            "verus! { proof fn proof_only() { #[verus::trusted] #[verifier::external_body] proof fn inner() ensures false {} } }",
        ] {
            assert!(functions("a", &format!("{CHECKED}{extra}")).is_err());
        }
        assert!(declaration("#[cfg_attr(verus_only, verus::trusted)] mod a;", "a", false).is_err());
        assert!(declaration("#![verus::trusted] #[verus_verify] mod a;", "a", true).is_err());
        for attr in [
            "#[verifier::external]",
            "#[verifier::external_body]",
            "#[verus::trusted]",
            "#[verus_verify(external_body)]",
        ] {
            let source = format!(
                "{CHECKED} {attr} #[verus_spec(r => ensures r)] fn helper() -> bool {{ true }}"
            );
            assert!(functions("a", &source).is_err());
        }
    }
}
