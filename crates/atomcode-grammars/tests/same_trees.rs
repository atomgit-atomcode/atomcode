//! The compressed grammars parse exactly as the upstream ones.

use tree_sitter::{Language, Parser, Tree};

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

fn parser(language: tree_sitter_language::LanguageFn) -> Parser {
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

#[test]
fn kotlin_parses_as_upstream() {
    let mut ours = parser(atomcode_grammars::KOTLIN);
    let mut upstream = parser(tree_sitter_kotlin::LANGUAGE);
    // Cutting the source anywhere also covers error recovery, which walks far
    // more of the tables than valid code does.
    for end in (0..=KOTLIN.len()).filter(|end| end % 7 == 0 || *end == KOTLIN.len()) {
        for source in [&KOTLIN[..end], &KOTLIN[end..]] {
            let (ours, upstream) = (
                ours.parse(source, None).unwrap(),
                upstream.parse(source, None).unwrap(),
            );
            assert_eq!(nodes(&ours), nodes(&upstream), "cut at {end}");
        }
    }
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
