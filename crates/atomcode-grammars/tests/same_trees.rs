//! The compressed grammars parse exactly as the upstream ones.
#![cfg(all(feature = "bash", feature = "code"))]

use tree_sitter::{Language, Parser, Tree};
use tree_sitter_language::LanguageFn;

const KOTLIN: &str = r##"
@file:JvmName("Sample")
package demo.app

import kotlin.math.max as biggest
import demo.other.*

/* outer /* nested */ comment */
sealed interface Shape<out T : Any> { val area: Double }

data class Circle(private val r: Double = 1.0) : Shape<Int> {
    override val area by lazy { Math.PI * r * r }
    companion object Factory { fun unit() = Circle() }
}

enum class Colour(val rgb: Int) { RED(0xFF0000), BLUE(0x0000FF); fun hex() = "#$rgb" }

suspend inline fun <reified T> List<T>.pick(crossinline f: (T) -> Boolean): T? {
    for ((i, item) in withIndex()) { if (f(item) && i !in 3..5) return item else continue }
    return null
}

object Registry { operator fun get(key: String): String = """raw $key ${key.length + 1} "quoted" """ }

fun main(args: Array<String>) {
    val x = when (val n = args.size) { 0 -> "none"; in 1..3 -> "few ${"nested ${n}"}"; else -> "many" }
    try { println(x?.length ?: throw IllegalStateException()) } catch (e: Exception) { } finally { }
    label@ while (true) { do { break@label } while (x != "") }
    listOf(1, 2).map { it shl 2 }.filter(Int::isOdd).forEach(::println)
}
"##;

const BASH: &str = r##"#!/bin/bash
set -euo pipefail; export A=1 B="x ${A:-y} $(date +%s)" # comment
f() { local x=$1; [[ $x =~ ^a.*b$ && -f "$x" ]] && echo "${x//a/b}" >&2 || return $((x + 1)); }
for i in {1..3} "$@"; do case $i in a|b) f "$i" ;; *) continue ;; esac; done
cat <<'EOF' | grep -v 'x' > /tmp/out 2>&1 &
literal $text
EOF
while read -r line; do arr+=("$line"); done < <(ls -la | awk '{print $1}')
if ! test -n "${arr[@]:0:2}"; then rm -rf -- `pwd`/x; elif true; then :; else exit; fi
"##;

const C: &str = r##"#include <stdio.h>
#define MAX(a, b) ((a) > (b) ? (a) : (b))
typedef struct node { int value; struct node *next; unsigned flag : 1; } node_t;
enum colour { RED = 1, BLUE };
static const char *const names[] = {"a\n", [1] = "b"};
int main(int argc, char **argv) {
  int (*fn)(const char *, ...) = printf; union { float f; long l; } u = {.f = 1.5e3f};
  for (int i = 0; i < argc; ++i) { switch (i) { case 0: continue; default: goto end; } }
#ifdef DEBUG
  fn("%d", MAX(1, (int)sizeof(node_t)));
#endif
end: do { u.l <<= 2; } while (!u.l); return 0;
}
"##;

const CPP: &str = r##"#include <vector>
namespace a::b { template <typename T, int N = 3> concept Small = sizeof(T) < N;
template <class T> class Box final : public Base<T>, private virtual Other {
 public: explicit Box(T &&v) noexcept : v_{std::move(v)} {} virtual ~Box() = default;
  auto operator<=>(const Box &) const = default; operator bool() const override { return !!v_; }
 private: T v_; static inline constexpr int k = 0b1010'1010; }; }
using namespace std; enum class E : char { A, B };
auto f(auto &&...args) -> decltype(auto) { return (args + ...); }
int main() { auto l = [&, x = 1](int y) mutable -> int { return x += y; };
  for (const auto &[k, v] : map) { if (auto it = m.find(k); it != m.end()) co_await v; }
  try { throw std::runtime_error(R"x(raw "s")x"); } catch (const std::exception &e) { delete p; } catch (...) {} }
"##;

const C_SHARP: &str = r##"using System.Linq; global using X = System.Int32;
namespace Demo.App;
[Serializable] public abstract partial class Shape<T> : IShape where T : class, new() {
  public required string Name { get; init; } = "x"; event Action? Changed;
  protected virtual async Task<int> Run(ref int a, params string[] rest) => await Task.FromResult(a);
  public static Shape<T> operator +(Shape<T> a, Shape<T> b) { checked { return a ?? b; } }
}
record struct Point(int X, int Y = 0);
class Program { static void Main() {
  var q = from s in names where s.Length > 3 orderby s descending select new { s, L = s.Length };
  var t = o switch { Point { X: > 1 } p when p.Y != 2 => $"a {p.X:N2} {{b}}", null => @"c:\d", _ => """raw "x" """ };
#if DEBUG
  foreach (var (a, b) in d) { using var f = Open(a); lock (f) { yield return b; } }
#endif
  try { } catch (Exception e) when (e is not null) { throw; } finally { } } }
"##;

const GO: &str = r##"package main

import ( "fmt"; str "strings" )

type Shape[T ~int | string] interface { Area() float64; comparable }
type point struct { X, Y int `json:"x"`; *Base }
const ( A = iota; B )

func (p *point) Move(dx int, rest ...string) (n int, err error) {
	defer func() { if r := recover(); r != nil { err = fmt.Errorf("%v", r) } }()
	for i, c := range rest { switch { case i > 1 && c != "": fallthrough; default: break } }
	select { case v, ok := <-ch: _ = v; _ = ok; case out <- 1: }
	go p.Move(0x1F, []string{"a", 2: `raw`}...)
	m := map[string]func(int) int{"x": func(i int) int { return i &^ 1 }}
	return Max[int](m["x"](1), 2), nil
}
"##;

const JAVA: &str = r##"package demo.app;
import static java.util.List.of; import java.util.*;
/** doc */ @Deprecated(since = "1") public sealed abstract class Shape<T extends Number & Comparable<T>> permits Circle {
  private static final long X = 0xFFL; static { System.out.println('c'); }
  record Point(int x, int... y) implements Runnable { Point { assert x > 0 : "neg"; } public void run() {} }
  enum Colour { RED(1) { int f() { return 2; } }, BLUE; Colour(int... v) {} }
  protected synchronized <R> R go(final Map<String, ? super T[]> m) throws Exception {
    outer: for (var e : m.entrySet()) { if (e instanceof Map.Entry<?, ?> x && x != null) continue outer; }
    int r = switch (k) { case 1, 2 -> 3; default -> { yield 4; } };
    try (var in = open()) { Function<Integer, Integer> f = a -> a >>> 1; } catch (A | B e) { throw e; } finally { }
    return (R) new Object() { }; } }
"##;

const JAVASCRIPT: &str = r##"#!/usr/bin/env node
import def, { a as b } from "./x.js"; export default class A extends (B ?? C) {
  #priv = 1; static { this.x = 0 } get v() { return this.#priv } async *gen(a = 1, ...r) { yield* await r }
}
export const f = async ({ x, y: [z] = [] }) => x?.[z] ?? `t ${z + `n ${1}`} e`, re = /[/\]]+(?<n>a)/giu
label: for (const k of m) { if (k in o) continue label; else break }
var o = { [f]: 1, m() {}, ...rest, "s": 0x1f, 'q': 1_000n }
const el = <Foo.Bar a="1" {...p}>text {x && <b/>} &amp;</Foo.Bar>
try { throw new Error } catch { delete o.a, void 0 } finally { a ||= b ** 2 }
switch (x) { case 1: default: do { i++ } while (i < 3) }
"##;

const PHP: &str = r##"<h1><?= $title ?></h1>
<?php declare(strict_types=1); namespace App\Models; use Foo\{Bar, Baz as Q}; use function strlen;
#[Attr(1)] abstract class A extends B implements C, D { use T { x as protected y; } const X = 'a';
  public function __construct(private readonly ?int $a = null, protected int|string ...$r) {}
  public static function make(array &$x): static { return new static(...$x); } }
enum Suit: string { case H = 'h'; public function l(): string { return match ($this) { self::H => 'x', default => throw new E() }; } }
$f = fn(int $x) => $x <=> 1; $g = function () use (&$f) { yield 'k' => $f?->a['b'] ?? "v {$f->x} $f[0]"; };
foreach ($a as ['k' => $k, 1 => $v]): if ($k): echo $v; elseif (!$v): continue; endif; endforeach;
$s = <<<EOT
  heredoc {$a['b']} text
  EOT;
try { list($a, , $b) = [1, 2, 3]; } catch (E | F $e) { } finally { goto end; } end: ?>
<p>tail</p>
"##;

const PYTHON: &str = r##"from __future__ import annotations
import os.path as p, sys
@dec(1)
async def f[T](a, /, b: int = 1, *args, c, **kw) -> dict[str, T]:
    """doc"""
    async with open(a) as x, y: await x
    return {k: v for k, v in kw.items() if k not in args and v is not None}

class A(B, metaclass=M):
    x: int = 0x1F; y = lambda *a: (yield)
    def g(self):
        match self:
            case {"a": [1, *rest], **kw} if rest: pass
            case A(x=1) | None: raise E from None
            case _:
                global z
        try:
            assert (n := 10) > 1, f"a {n!r:>{w}} {{b}}" rb'\x00'
        except* (E, F) as e: del e
        else: print(*a, sep='\n')
        finally:
            while True: break
if __name__ == "__main__": a[1:2, ..., ::3] @= ~b ** -c // 2
"##;

const RUST: &str = r##"#![allow(dead_code)]
use std::{fmt::{self, Display}, io::*}; /* a /* b */ c */
#[derive(Debug, Clone)] pub(crate) struct S<'a, T: ?Sized + 'a, const N: usize = 3>(pub &'a T, [u8; N]) where T: Display;
enum E { A { x: i32 }, B(u8) = 2, C }
unsafe impl<T> Trait for S<'_, T> { type X<'b> = &'b dyn Fn(T) -> bool; const K: u8 = b'\n'; async fn f(&mut self) -> impl Iterator<Item = T> { self.g().await?; loop { break 'a 1 } } }
macro_rules! m { ($($x:expr),* $(,)?) => { $( println!("{}", $x); )* }; }
fn main() { let S(ref a, [first, .., last]) = s else { return };
  let r = r#"raw "q" "#; let c = move |x: u32| x as f64 * 1.5e-3_f64;
  match x { E::A { x: n @ 1..=5 } if n > 2 => {}, E::B(0 | 1) => (), _ => unreachable!() }
  if let Some(x) = o && x { 'l: for i in 0..10 { continue 'l; } } let t = <Vec<_> as Into<X>>::into(v)[0].0; }
"##;

const TYPESCRIPT: &str = r##"import type { A } from "./a"; export * as ns from 'b';
declare module "m" { export function f(x?: number): asserts x is number; }
abstract class C<T extends keyof U = "k"> extends B<T> implements I, J {
  constructor(private readonly a: string, public b?: number) { super() } declare x: unique symbol; static override get y(): this { return this! }
}
type M<T> = { readonly [K in keyof T as `get${K & string}`]-?: T[K] extends infer R ? R : never } | [a: string, ...rest: number[]];
enum E { A = 1 << 2, B } const enum F { X = "x" } namespace N.O { export let z = <any>w; }
function g(this: Window, x: string): void; function g<const T>(x: T | undefined = undefined) { return x satisfies unknown as T }
@dec() class D { @prop({ a: 1 }) p: Map<string, () => void> = new Map<string, () => void>(); [k: string]: any }
let a = b?.c!.d ?? (async <T,>(x: T) => await x)<number>(1); for (const x of y as Z[]) { if (typeof x === "bigint") continue }
"##;

const TSX: &str = r##"import React from "react";
interface Props<T> extends Base { items: T[]; render?: (x: T) => JSX.Element }
export const List = <T extends object,>({ items, ...rest }: Props<T>) => {
  const [s, set] = useState<string | null>(null);
  return (<><ul className="a" {...rest} onClick={(e) => set(`${e}`)}>{items.map((i, n) => <li key={n}>{i as any} text &nbsp;</li>)}</ul>
    {/* c */}{s ? <Foo.Bar<string> a={1} /> : null}</>);
};
"##;

fn parser(language: LanguageFn) -> Parser {
    let mut parser = Parser::new();
    parser.set_language(&Language::from(language)).unwrap();
    parser
}

/// Every node with its span and flags: `to_sexp` leaves out positions and tokens.
fn nodes(tree: &Tree) -> Vec<(u16, bool, bool, std::ops::Range<usize>)> {
    let mut cursor = tree.walk();
    let mut nodes = Vec::new();
    loop {
        let node = cursor.node();
        nodes.push((
            node.kind_id(),
            node.is_error(),
            node.is_missing(),
            node.byte_range(),
        ));
        if cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return nodes;
            }
        }
    }
}

/// Cutting the source anywhere also covers error recovery, which walks far more of
/// the tables than valid code does.
fn assert_parses_alike(source: &str, ours: LanguageFn, upstream: LanguageFn) {
    let (mut ours, mut upstream) = (parser(ours), parser(upstream));
    for end in (0..=source.len()).filter(|end| end % 7 == 0 || *end == source.len()) {
        for part in [&source[..end], &source[end..]] {
            let (ours, upstream) = (
                ours.parse(part, None).unwrap(),
                upstream.parse(part, None).unwrap(),
            );
            assert_eq!(nodes(&ours), nodes(&upstream), "cut at {end}");
        }
    }
}

macro_rules! parses_as_upstream {
    ($($test:ident: $language:ident, $upstream:expr;)*) => {$(
        #[test]
        fn $test() {
            assert_parses_alike($language, atomcode_grammars::$language, $upstream);
        }
    )*};
}

parses_as_upstream! {
    bash: BASH, tree_sitter_bash::LANGUAGE;
    c: C, tree_sitter_c::LANGUAGE;
    c_sharp: C_SHARP, tree_sitter_c_sharp::LANGUAGE;
    cpp: CPP, tree_sitter_cpp::LANGUAGE;
    go: GO, tree_sitter_go::LANGUAGE;
    java: JAVA, tree_sitter_java::LANGUAGE;
    javascript: JAVASCRIPT, tree_sitter_javascript::LANGUAGE;
    kotlin: KOTLIN, tree_sitter_kotlin::LANGUAGE;
    php: PHP, tree_sitter_php::LANGUAGE_PHP;
    python: PYTHON, tree_sitter_python::LANGUAGE;
    rust: RUST, tree_sitter_rust::LANGUAGE;
    tsx: TSX, tree_sitter_typescript::LANGUAGE_TSX;
    typescript: TYPESCRIPT, tree_sitter_typescript::LANGUAGE_TYPESCRIPT;
}

#[test]
fn first_use_from_many_threads_is_one_language() {
    let threads: Vec<_> = (0..8)
        .map(|_| {
            std::thread::spawn(|| {
                let tree = parser(atomcode_grammars::KOTLIN)
                    .parse("fun a() = 1", None)
                    .unwrap();
                assert!(!tree.root_node().has_error());
                // SAFETY: takes no arguments and returns the shared language.
                unsafe { atomcode_grammars::KOTLIN.into_raw()() as usize }
            })
        })
        .collect();
    let mut languages: Vec<_> = threads.into_iter().map(|t| t.join().unwrap()).collect();
    languages.dedup();
    assert_eq!(languages.len(), 1);
}
