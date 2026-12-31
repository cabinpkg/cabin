//! Ordinary Windows object commands after edge lookup. Rule existence,
//! path canonicalization and process launch are separate obligations.

use super::*;
use crate::escape::{has_bad, pipe_name};
use crate::join::{command_splits_to, has_nul, program_name};
use crate::lexer_model::Unit;
use crate::manifest_model::{
    CommandSource, Statement, binds, edge_env, eval_paths, lookup_command, read_statements,
};
use crate::statement::{
    all_spellable, paths_of, reads_as_statements, resolves, spellable, statements_of,
};
use cabin_driver::CompileAction;
use cabin_driver::dialect::{arg_texts, rsp_line};
use cabin_driver::lower::{
    compile_argv_words, compile_lowerable, msvc_compile_dep_words, msvc_compile_head_words,
    msvc_compile_include_words, msvc_compile_mode_words, msvc_precompile_words, pch_option_words,
    texts,
};

verus! {

spec fn ordinary(c: CompileAction) -> bool {
    &&& c.mode is Object
    &&& c.compiler_wrapper is None
    &&& c.modules is None
    &&& c.header_units@.len() == 0 && c.header_map is None
    &&& c.pch is None
    &&& !c.clang_depfile && !c.clang_cl
}

/// An invocation at the byte limit still fits. Cabin also leaves it
/// inline without a reserved file or with an existing @argument. The
/// latter is one CRT argument, before the compiler reads that file.
spec fn inline(c: CompileAction, limit: usize) -> bool {
    let argv = compile_argv_words(Dialect::Msvc, c);
    ||| c.depfile is None
    ||| vstd::utf8::encode_utf8(rsp_line(true, argv)).len() <= limit
    ||| exists|i: int| 1 <= i < argv.len() && {
        let bytes = vstd::utf8::encode_utf8(#[trigger] argv[i]);
        bytes.len() > 0 && bytes[0] == b'@'
    }
}

spec fn clean(argv: Seq<Seq<char>>) -> bool {
    forall|i: int| 0 <= i < argv.len() ==> !has_bad(#[trigger] argv[i])
}

/// For this case the driver requires a supported /std: and no GNU extensions.
/// A valid CRT program name is needed only to decode, not to print.
spec fn admitted(c: CompileAction) -> bool {
    &&& compile_lowerable(Dialect::Msvc, c)
    &&& spellable(path_text(c.source))
    &&& spellable(path_text(c.object))
    &&& all_spellable(texts(c.flag_files@))
    &&& !has_bad(c.description@)
    &&& clean(compile_argv_words(Dialect::Msvc, c))
}

pub(super) closed spec fn accepted(action: BuildAction, limit: usize) -> bool {
    action matches BuildAction::Compile(c) && ordinary(c) && inline(c, limit) && admitted(c)
}

spec fn invocation(c: CompileAction) -> bool {
    let argv = compile_argv_words(Dialect::Msvc, c);
    let n = argv.len();
    &&& n >= 4 && argv[0] == path_text(c.compiler)
    &&& argv[n - 3] == "-c"@
    &&& argv[n - 2] == (if c.standard is C { "/Tc"@ } else { "/Tp"@ }) + path_text(c.source)
    &&& argv[n - 1] == "/Fo"@ + path_text(c.object)
}

spec fn recovers(line: Seq<char>, argv: Seq<Seq<char>>) -> bool {
    &&& command_splits_to(line, argv)
    &&& forall|actual: Seq<Seq<char>>| #[trigger] command_splits_to(line, actual) ==> actual == argv
}

spec fn interpreted(c: CompileAction, s: Statement, file: spec_fn(Seq<char>) -> Seq<char>) -> bool {
    let argv = compile_argv_words(Dialect::Msvc, c);
    let env = edge_env(s.bindings, file);
    &&& env("description"@) == c.description@
    &&& program_name(path_text(c.compiler)) ==> recovers(env("command"@), argv)
    &&& forall|rules: Map<Seq<char>, Seq<Unit>>| rules.dom().contains(s.line.rule)
        ==> #[trigger] lookup_command(s, rules, file) == Some(CommandSource::Edge(env("command"@)))
    &&& file(pipe_name()) == seq!['|'] ==> {
        &&& eval_paths(s.line.outputs, env) == seq![path_text(c.object)]
        &&& eval_paths(s.line.explicit, env) == seq![path_text(c.source)]
        &&& eval_paths(s.line.implicit, env) == seq![TOOLCHAIN_STAMP@] + texts(c.flag_files@)
        &&& eval_paths(s.line.order_only, env).len() == 0
    }
}

spec fn object(c: CompileAction, s: Statement) -> bool {
    &&& admitted(c)
    &&& invocation(c)
    &&& s.line.rule == (if c.standard is C { "c_compile"@ } else { "cxx_compile"@ })
    &&& binds(s.bindings, "command"@)
    &&& forall|file: spec_fn(Seq<char>) -> Seq<char>| #[trigger] interpreted(c, s, file)
}

pub(super) closed spec fn emitted(
    actions: Seq<BuildAction>, limit: usize, text: Seq<char>,
) -> bool {
    read_statements(text, actions.len()) matches Some((ss, rest)) && {
        &&& rest.len() == 0
        &&& ss.len() == actions.len()
        &&& forall|i: int| 0 <= i < actions.len() ==> (
            #[trigger] actions[i] matches BuildAction::Compile(c) ==> (
                ordinary(c) && inline(c, limit) ==> object(c, ss[i])
            )
        )
    }
}

proof fn lemma_argv(c: CompileAction)
    requires ordinary(c),
    ensures invocation(c),
{
    // Only the driver, the first word, and the closing words matter.
    hide(msvc_compile_head_words);
    hide(msvc_compile_dep_words);
    hide(msvc_compile_include_words);
    hide(msvc_precompile_words);
    hide(msvc_compile_mode_words);
    hide(pch_option_words);
    let argv = compile_argv_words(Dialect::Msvc, c);
    let head = msvc_compile_head_words(c);
    let mode = msvc_compile_mode_words(c);
    let start = argv.len() - mode.len();
    assert(head.len() > 0 && head[0] == path_text(c.compiler)) by {
        reveal(msvc_compile_head_words);
    }
    assert(mode.len() == 3 && mode[0] == "-c"@ && mode[2] == "/Fo"@ + path_text(c.object)
        && mode[1] == (if c.standard is C { "/Tc"@ } else { "/Tp"@ }) + path_text(c.source)) by {
        reveal(msvc_compile_mode_words);
    }
    assert(argv.skip(start) =~= mode);
    assert(argv[start] == mode[0] && argv[start + 1] == mode[1] && argv[start + 2] == mode[2]);
}

spec fn pair(line: Seq<char>, description: Seq<char>) -> Seq<(Seq<char>, Seq<char>)> {
    seq![("command"@, line), ("description"@, description)]
}

proof fn lemma_binding(s: Statement, line: Seq<char>, description: Seq<char>,
    file: spec_fn(Seq<char>) -> Seq<char>)
    requires resolved(s, pair(line, description)),
    ensures
        binds(s.bindings, "command"@),
        edge_env(s.bindings, file)("command"@) == line,
        edge_env(s.bindings, file)("description"@) == description,
{
    reveal_strlit("command");
    reveal_strlit("description");
    reveal_with_fuel(Seq::filter, 3);
    assert(resolves(s.bindings, pair(line, description), file, "command"@));
    assert(resolves(s.bindings, pair(line, description), file, "description"@));
}

spec fn printed(c: CompileAction, edge: LoweredAction, bindings: Seq<(Variable, String)>,
    line: Seq<char>) -> bool {
    let argv = compile_argv_words(Dialect::Msvc, c);
    &&& named(edge.kind, bindings) == pair(line, c.description@)
    &&& !has_bad(line) == clean(argv)
    &&& program_name(path_text(c.compiler)) ==> recovers(line, argv)
}

#[verifier::spinoff_prover]
proof fn lemma_print<Q, R>(
    c: CompileAction, edge: LoweredAction, runner: &str, t: bool, limit: usize, shell: Q, request: R,
    result: Result<Vec<(Variable, String)>, NinjaError>,
) where
    Q: Fn(&[String]) -> Result<String, NinjaError>,
    R: Fn(&CollateAction) -> (String, String),
    requires
        ordinary(c),
        inline(c, limit),
        lowers_with_description(Dialect::Msvc, BuildAction::Compile(c), edge),
        host_bindings.ensures(
            (&BuildAction::Compile(c), &edge, Dialect::Msvc, (runner, t), (true, limit), shell, request),
            result,
        ),
    ensures
        match result {
            Ok(b) => exists|line: Seq<char>| #[trigger] printed(c, edge, b@, line),
            Err(_) => !clean(compile_argv_words(Dialect::Msvc, c)),
        },
{
    let a = BuildAction::Compile(c);
    let d = Dialect::Msvc;
    let argv = compile_argv_words(d, c);
    assert(runner_words(edge, runner@, t) =~= argv);
    assert(edge_bindings.ensures(
        (&a, &edge, d, (runner, t), (true, limit), windows_join, request), result,
    ));
    assert(launch(a, edge, d, t, true, limit, windows_join, argv, seq![], result));
    assert forall|args: &[String], line: String|
        #[trigger] windows_join.ensures((args,), Ok(line)) && words(args@) == argv
        && can_use_response(a, edge, d, true)
        implies vstd::utf8::encode_utf8(line@).len() <= limit by {
        assert(arg_texts(args@) =~= argv);
        assert(response_prefix(d, a, true).len() == 1);
        let tail = edge.command@.skip(1);
        assert forall|i: int| 1 <= i < argv.len() implies {
            let bytes = vstd::utf8::encode_utf8(#[trigger] argv[i]);
            bytes.len() == 0 || bytes[0] != b'@'
        } by {
            assert(tail[i - 1]@ == argv[i]);
            assert(!response_reference(tail[i - 1]));
        }
    }
    let (args, line) = choose|args: &[String], line: Result<String, NinjaError>|
        #[trigger] windows_join.ensures((args,), line)
            && words(args@) == argv && bound_command(edge, d, t, line, seq![], result);
    assert(arg_texts(args@) =~= argv);
    lemma_argv(c);
    match line {
        Err(_) => {
            let i = choose|i: int| 0 <= i < args@.len() && has_nul((#[trigger] args@[i])@);
            assert(has_bad(args@[i]@));
            assert(has_bad(argv[i]));
        },
        Ok(value) => {
            assert(args@[0]@ == path_text(c.compiler));
            assert(program_name(path_text(c.compiler)) ==> recovers(value@, argv));
            assert(has_bad(value@) == !clean(argv)) by {
                if has_bad(value@) {
                    let i = choose|i: int| 0 <= i < args@.len() && has_bad((#[trigger] args@[i])@);
                    assert(has_bad(argv[i]));
                }
                assert forall|i: int| 0 <= i < argv.len() && !has_bad(value@)
                    implies !has_bad(#[trigger] argv[i]) by {
                    assert(!has_bad(args@[i]@));
                }
            }
            assert(command_pairs(edge, d, t, value@, seq![]) =~= pair(value@, c.description@));
            if let Ok(b) = result {
                assert(printed(c, edge, b@, value@));
            }
        },
    }
}

proof fn lemma_spelling(c: CompileAction, edge: LoweredAction, b: Seq<(Variable, String)>)
    requires
        ordinary(c),
        compile_lowerable(Dialect::Msvc, c),
        lowers_with_description(Dialect::Msvc, BuildAction::Compile(c), edge),
        exists|line: Seq<char>| #[trigger] printed(c, edge, b, line),
    ensures
        admitted(c) == (edge_spellable(edge) && values_spellable(b)),
{
    let line = choose|line: Seq<char>| printed(c, edge, b, line);
    assert(texts(edge.outputs@) =~= seq![path_text(c.object)]);
    assert(texts(edge.inputs@) =~= seq![path_text(c.source)]);
    assert(texts(edge.outputs@)[0] == path_text(c.object));
    assert(texts(edge.inputs@)[0] == path_text(c.source));
    assert(texts(edge.implicit_inputs@) =~= texts(c.flag_files@));
    assert(edge.dyndep is None);
    assert(edge_spellable(edge) == (spellable(path_text(c.object)) && spellable(path_text(c.source))
        && all_spellable(texts(c.flag_files@))));
    assert(named(edge.kind, b) == pair(line, c.description@));
    assert(named(edge.kind, b).len() == b.len());
    assert(b.len() == 2);
    assert(b[0].1@ == line && b[1].1@ == c.description@);
    assert(values_spellable(b) == (!has_bad(line) && !has_bad(c.description@))) by {
        assert forall|i: int| 0 <= i < b.len() implies
            (#[trigger] b[i]).1@ == if i == 0 { line } else { c.description@ } by {}
    }
}

#[verifier::spinoff_prover]
proof fn lemma_object(
    c: CompileAction, edge: LoweredAction, b: Seq<(Variable, String)>,
)
    requires
        ordinary(c),
        compile_lowerable(Dialect::Msvc, c),
        lowers_with_description(Dialect::Msvc, BuildAction::Compile(c), edge),
        exists|line: Seq<char>| #[trigger] printed(c, edge, b, line),
        spelled(edge, b),
        resolved(statement_of(edge, b), named(edge.kind, b)),
    ensures object(c, statement_of(edge, b)),
{
    let s = statement_of(edge, b);
    let line = choose|line: Seq<char>| printed(c, edge, b, line);
    lemma_spelling(c, edge, b);
    lemma_argv(c);
    assert(printed(c, edge, b, line));
    lemma_binding(s, line, c.description@, |_: Seq<char>| seq![]);
    assert(admitted(c));
    assert(texts(edge.implicit_inputs@) =~= texts(c.flag_files@));
    assert(edge.dyndep is None);
    assert(texts(edge.outputs@) =~= seq![path_text(c.object)]);
    assert(texts(edge.inputs@) =~= seq![path_text(c.source)]);
    assert(s.line.rule == (if c.standard is C { "c_compile"@ } else { "cxx_compile"@ }));
    assert forall|file: spec_fn(Seq<char>) -> Seq<char>| #[trigger] interpreted(c, s, file) by {
        lemma_binding(s, line, c.description@, file);
        if file(pipe_name()) == seq!['|'] {
            assert(paths_of(s, edge, file));
        }
    }
}

/// One ordinary compile that stays inline is admitted exactly when the host
/// callback succeeds and its statement can be spelled. Ninja then reads
/// that statement as the compile's command and paths.
#[verifier::spinoff_prover]
proof fn lemma_command<Q, R>(
    c: CompileAction, edge: LoweredAction, runner: &str, t: bool, limit: usize, shell: Q, request: R,
    result: Result<Vec<(Variable, String)>, NinjaError>,
) where
    Q: Fn(&[String]) -> Result<String, NinjaError>,
    R: Fn(&CollateAction) -> (String, String),
    requires
        ordinary(c),
        inline(c, limit),
        compile_lowerable(Dialect::Msvc, c),
        lowers_with_description(Dialect::Msvc, BuildAction::Compile(c), edge),
        host_bindings.ensures(
            (&BuildAction::Compile(c), &edge, Dialect::Msvc, (runner, t), (true, limit), shell, request),
            result,
        ),
    ensures
        match result {
            Ok(b) => {
                &&& admitted(c) == (edge_spellable(edge) && values_spellable(b@))
                &&& spelled(edge, b@) && resolved(statement_of(edge, b@), named(edge.kind, b@))
                    ==> object(c, statement_of(edge, b@))
            },
            Err(_) => !admitted(c),
        },
{
    lemma_print(c, edge, runner, t, limit, shell, request, result);
    if let Ok(b) = result {
        lemma_spelling(c, edge, b@);
        if spelled(edge, b@) && resolved(statement_of(edge, b@), named(edge.kind, b@)) {
            lemma_object(c, edge, b@);
        }
    }
}

#[verifier::spinoff_prover]
proof fn lemma_written<T, B, Q, R>(
    c: CompileAction, edge: LoweredAction, bindings: Seq<(Variable, String)>, runner: &str, limit: usize,
    translate: T, bind: B, shell: Q, request: R,
) where
    T: Fn(&BuildAction) -> bool,
    B: Fn(&BuildAction, &LoweredAction, bool) -> Result<Vec<(Variable, String)>, NinjaError>,
    Q: Fn(&[String]) -> Result<String, NinjaError>,
    R: Fn(&CollateAction) -> (String, String),
    requires
        ordinary(c),
        inline(c, limit),
        edge_written(Dialect::Msvc, translate, bind, BuildAction::Compile(c), edge, bindings),
        lowers(Dialect::Msvc, BuildAction::Compile(c), edge)
            ==> lowers_with_description(Dialect::Msvc, BuildAction::Compile(c), edge),
        resolved(statement_of(edge, bindings), named(edge.kind, bindings)),
        forall|a: &BuildAction, e: &LoweredAction, t: bool, r: Result<Vec<(Variable, String)>, NinjaError>|
            #[trigger] bind.ensures((a, e, t), r) ==> host_bindings.ensures(
                (a, e, Dialect::Msvc, (runner, t), (true, limit), shell, request), r,
            ),
    ensures
        object(c, statement_of(edge, bindings)),
{
    let a = BuildAction::Compile(c);
    let (t, values) = choose|t: bool, values: Vec<(Variable, String)>| {
        &&& #[trigger] translate.ensures((&a,), t)
        &&& lowerable(Dialect::Msvc, shown(a, t))
        &&& lowers(Dialect::Msvc, shown(a, t), edge)
        &&& #[trigger] bind.ensures((&shown(a, t), &edge, t), Ok(values))
        &&& values@ == bindings
    };
    assert(shown(a, t) == a);
    lemma_command(c, edge, runner, t, limit, shell, request, Ok(values));
}

#[verifier::spinoff_prover]
proof fn lemma_refused<T, B, Q, R>(
    c: CompileAction, error: NinjaError, runner: &str, limit: usize, translate: T, bind: B, shell: Q, request: R,
) where
    T: Fn(&BuildAction) -> bool,
    B: Fn(&BuildAction, &LoweredAction, bool) -> Result<Vec<(Variable, String)>, NinjaError>,
    Q: Fn(&[String]) -> Result<String, NinjaError>,
    R: Fn(&CollateAction) -> (String, String),
    requires
        ordinary(c),
        inline(c, limit),
        edge_refused(Dialect::Msvc, translate, bind, BuildAction::Compile(c), error),
        forall|a: &BuildAction, e: &LoweredAction, t: bool, r: Result<Vec<(Variable, String)>, NinjaError>|
            #[trigger] bind.ensures((a, e, t), r) ==> host_bindings.ensures(
                (a, e, Dialect::Msvc, (runner, t), (true, limit), shell, request), r,
            ),
    ensures
        !admitted(c),
{
    let d = Dialect::Msvc;
    let a = BuildAction::Compile(c);
    if compile_lowerable(d, c) {
        assert forall|t: bool, edge: LoweredAction, values: Vec<(Variable, String)>|
            #[trigger] lowers_with_description(d, a, edge)
            && #[trigger] bind.ensures((&a, &edge, t), Ok(values)) && statement_refused(edge, values@, error)
            implies !admitted(c) by {
            lemma_command(c, edge, runner, t, limit, shell, request, Ok(values));
        }
        assert forall|t: bool, edge: LoweredAction| #[trigger] lowers_with_description(d, a, edge)
            && #[trigger] bind.ensures((&a, &edge, t), Err(error)) implies !admitted(c) by {
            lemma_command(c, edge, runner, t, limit, shell, request, Err(error));
        }
        assert forall|t: bool| shown(a, t) == a by {}
    }
}

/// Apply the actual host callback to both ways an action can reach
/// the writer. Ordinary cl objects have no depfile to translate.
#[verifier::spinoff_prover]
pub(super) proof fn lemma_commands<T, B, Q, R>(
    actions: Seq<BuildAction>, text: Seq<char>, runner: &str, limit: usize,
    translate: T, bind: B, shell: Q, request: R,
) where
    T: Fn(&BuildAction) -> bool,
    B: Fn(&BuildAction, &LoweredAction, bool) -> Result<Vec<(Variable, String)>, NinjaError>,
    Q: Fn(&[String]) -> Result<String, NinjaError>,
    R: Fn(&CollateAction) -> (String, String),
    requires
        forall|a: &BuildAction, e: &LoweredAction, t: bool, r: Result<Vec<(Variable, String)>, NinjaError>|
            #[trigger] bind.ensures((a, e, t), r) ==> host_bindings.ensures(
                (a, e, Dialect::Msvc, (runner, t), (true, limit), shell, request), r,
            ),
    ensures
        forall|edges: Seq<LoweredAction>, bindings: Seq<Seq<(Variable, String)>>|
            #[trigger] written(Dialect::Msvc, translate, bind, actions, edges, bindings)
            && described(Dialect::Msvc, actions, edges)
            && (forall|i: int| 0 <= i < edges.len() ==> #[trigger] resolved(
                statement_of(edges[i], bindings[i]), named(edges[i].kind, bindings[i]),
            ))
            && reads_as_statements(text, edges, bindings) ==> emitted(actions, limit, text),
        forall|action: BuildAction, error: NinjaError|
            #[trigger] edge_refused(Dialect::Msvc, translate, bind, action, error)
                ==> !accepted(action, limit),
{
    let d = Dialect::Msvc;
    assert forall|action: BuildAction, error: NinjaError|
        #[trigger] edge_refused(d, translate, bind, action, error) implies !accepted(action, limit) by {
        if let BuildAction::Compile(c) = action {
            if ordinary(c) && inline(c, limit) {
                lemma_refused(c, error, runner, limit, translate, bind, shell, request);
            }
        }
    }
    assert forall|edges: Seq<LoweredAction>, bindings: Seq<Seq<(Variable, String)>>|
        #[trigger] written(d, translate, bind, actions, edges, bindings)
        && described(d, actions, edges)
        && (forall|i: int| 0 <= i < edges.len() ==> #[trigger] resolved(
            statement_of(edges[i], bindings[i]), named(edges[i].kind, bindings[i]),
        ))
        && reads_as_statements(text, edges, bindings) implies emitted(actions, limit, text) by {
        let ss = statements_of(edges, bindings);
        assert(read_statements(text + seq![], edges.len()) == Some((ss, seq![])));
        assert(text + seq![] =~= text);
        assert forall|i: int| 0 <= i < actions.len() implies (
            #[trigger] actions[i] matches BuildAction::Compile(c) ==> (
                ordinary(c) && inline(c, limit) ==> object(c, ss[i])
            )
        ) by {
            if let BuildAction::Compile(c) = actions[i] {
                if ordinary(c) && inline(c, limit) {
                    assert(shown(actions[i], false) == actions[i]);
                    lemma_written(c, edges[i], bindings[i], runner, limit, translate, bind, shell, request);
                }
            }
        }
    }
}

} // verus!
