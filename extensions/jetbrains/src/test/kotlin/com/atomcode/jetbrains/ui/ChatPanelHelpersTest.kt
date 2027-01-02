package com.atomcode.jetbrains.ui

import com.atomcode.jetbrains.i18n.AtomCodeBundle
import com.atomcode.jetbrains.daemon.MessageInfo
import com.atomcode.jetbrains.ui.input.slashCommandPrefix
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue

class ChatPanelHelpersTest {
    private val reviewTemplate = AtomCodeBundle.message("prompt.review")


    @Test
    fun `permissionArgumentsPreview keeps both ends of a long command`() {
        assertEquals("short", permissionArgumentsPreview("short"))
        val preview = permissionArgumentsPreview("a".repeat(5000) + "; rm -rf build")
        assertTrue(preview.startsWith("aaa"))
        assertTrue(preview.endsWith("; rm -rf build"))
        assertTrue(preview.contains("3814 characters not shown"))
        assertTrue(preview.length < 1300)
    }

    @Test
    fun `providerTypeField stands on the type the provider has`() {
        for (type in listOf("openai", "claude", "ollama", "anthropic", "responses", "deepseek-messages")) {
            assertEquals(type, providerTypeField(type).selectedItem)
        }
        assertEquals("openai", providerTypeField("").selectedItem)
    }

    @Test
    fun `providerTypeField offers each protocol under one name`() {
        fun offered(current: String) = providerTypeField(current).run { List(itemCount) { getItemAt(it) } }
        assertEquals(listOf("openai", "claude", "ollama"), offered("openai"))
        assertEquals(listOf("openai", "anthropic", "ollama"), offered("anthropic"))
        assertEquals(listOf("openai", "claude", "ollama", "responses"), offered("responses"))
    }

    @Test
    fun `decodeHistoryUserMessage preserves a plain prompt`() {
        assertEquals(
            HistoryUserMessage("How does this work?", emptyList()),
            decodeHistoryUserMessage("How does this work?"),
        )
    }

    @Test
    fun `decodeHistoryUserMessage restores prompt and attachment names`() {
        val stored = """The user has attached the following file(s)/selection(s) for context. The content is provided inline below - DO NOT use read_file to re-read them.

File: src/main.kt (lines 4-9)
```kotlin
fun main() = println("hello")
```

File: README.md
```markdown
# Example
```

User question: Review these files
and suggest improvements."""

        assertEquals(
            HistoryUserMessage(
                text = "Review these files\nand suggest improvements.",
                contextSummary = listOf("src/main.kt", "README.md"),
            ),
            decodeHistoryUserMessage(stored),
        )
    }

    @Test
    fun `summarizeToolArguments extracts bash command`() {
        assertEquals(
            "cargo test --workspace",
            summarizeToolArguments("bash", """{"command":"cargo test --workspace"}"""),
        )
    }

    @Test
    fun `summarizeToolArguments collapses command whitespace`() {
        assertEquals(
            "git status --short",
            summarizeToolArguments("bash", """{"command":"git status\n  --short"}"""),
        )
    }

    @Test
    fun `summarizeToolArguments omits unknown tool arguments`() {
        assertEquals("", summarizeToolArguments("unknown", """{"token":"secret"}"""))
    }

    @Test
    fun `toolResultStatus distinguishes incomplete review`() {
        assertEquals(
            "incomplete",
            toolResultStatus(false, "Code review incomplete (MaxRounds)"),
        )
        assertEquals("failed", toolResultStatus(false, "command failed"))
        assertEquals("done (42ms)", toolResultStatus(true, "ok", 42))
    }

    @Test
    fun `extractLastCodeBlock handles longer fence with inner backticks`() {
        val markdown = fencedArtifactMarkdown("kotlin", "val fence = \"```\"")
        assertEquals("val fence = \"```\"", extractLastCodeBlock(markdown))
    }

    @Test
    fun `fencedArtifactMarkdown uses longer outer fence for standalone inner fence`() {
        val content = "before\n```\nafter"
        val markdown = fencedArtifactMarkdown("markdown", content)

        assertEquals("````markdown\nbefore\n```\nafter\n````\n", markdown)
        assertEquals(content, extractLastCodeBlock(markdown))
    }

    @Test
    fun `extractLastCodeBlock returns null for text without code blocks`() {
        assertNull(extractLastCodeBlock("Hello world"))
    }

    @Test
    fun `extractLastCodeBlock extracts a single code block`() {
        val result = extractLastCodeBlock("```kotlin\nval x = 1\n```")
        assertEquals("val x = 1", result)
    }

    @Test
    fun `extractLastCodeBlock returns the last of multiple blocks`() {
        val text = """```python
print("first")
```
Some text in between
```kotlin
val x = 1
```"""
        val result = extractLastCodeBlock(text)
        assertEquals("val x = 1", result)
    }

    @Test
    fun `extractLastCodeBlock handles an empty code block`() {
        val result = extractLastCodeBlock("```\n```")
        assertEquals("", result)
    }

    @Test
    fun `extractLastCodeBlock preserves the language specifier in match but not in content`() {
        val result = extractLastCodeBlock("""```python
def hello():
    pass
```""")
        assertEquals("def hello():\n    pass", result)
    }

    @Test
    fun `extractLastCodeBlock trims trailing whitespace from the extracted block`() {
        val result = extractLastCodeBlock("""```json
{"key": "value"}

```""")
        assertEquals("{\"key\": \"value\"}", result)
    }

    // --- slashPromptTemplate ---

    @Test
    fun `slashPromptTemplate transforms slash review`() {
        assertEquals(
            reviewTemplate,
            slashPromptTemplate("/review"),
        )
    }

    @Test
    fun `slashPromptTemplate appends suffix when present`() {
        val result = slashPromptTemplate("/review some specific code")
        assertEquals(
            "$reviewTemplate\n\nsome specific code",
            result,
        )
    }

    @Test
    fun `slashPromptTemplate returns null for unknown command`() {
        assertNull(slashPromptTemplate("/unknown"))
    }

    @Test
    fun `slashPromptTemplate returns null for non-command input`() {
        assertNull(slashPromptTemplate("just a normal message"))
    }

    @Test
    fun `slashPromptTemplate handles suffix with extra whitespace`() {
        val result = slashPromptTemplate("/review   \n  multiple words\nhere  \n")
        assertEquals(
            "$reviewTemplate\n\nmultiple words\nhere",
            result,
        )
    }

    @Test
    fun `slashPromptTemplate is case insensitive for commands`() {
        assertEquals(
            reviewTemplate,
            slashPromptTemplate("/REVIEW"),
        )
    }

    @Test
    fun `slashCommandPrefix returns command while typing`() {
        assertEquals("/login", slashCommandPrefix("/login"))
    }

    @Test
    fun `slashCommandPrefix stops after completed command inserts trailing space`() {
        assertNull(slashCommandPrefix("/login "))
    }

    @Test
    fun `isInternalHistoryUserMessage hides system reminder tails`() {
        assertTrue(
            isInternalHistoryUserMessage("<system-reminder>\nCurrent date: today\n</system-reminder>"),
        )
    }

    @Test
    fun `isInternalHistoryUserMessage hides verification nudges`() {
        assertTrue(
            isInternalHistoryUserMessage("You made code edits but have not verified them. Run a fast check (`cargo check`)."),
        )
    }

    @Test
    fun `isInternalHistoryUserMessage hides legacy synthetic prefixes`() {
        listOf(
            "Output limit hit — your last response was cut off before finishing.",
            "Output limit hit. If the task is already complete, just output a short summary.",
            "[PLAN MODE ACTIVATED] read only",
            "[Context was compressed] summary",
            "[Additional context from user]: note",
            "[SYNTAX CHECK: broken braces]",
            "[DEV SERVER ERROR in app.log:]",
            "[Auto-read from error: src/main.rs]",
            "[Images returned by the tool calls above are attached for you to view.]",
        ).forEach {
            assertTrue(isInternalHistoryUserMessage(it), "expected internal prefix: $it")
        }
    }

    @Test
    fun `isInternalHistoryUserMessage keeps real user messages with similar wording`() {
        assertFalse(
            isInternalHistoryUserMessage("Output limit hit when running pytest; how do I debug it?"),
        )
    }

    @Test
    fun `isInternalHistoryAssistantMessage hides verify cadence assistants`() {
        assertTrue(
            isInternalHistoryAssistantMessage(
                MessageInfo(
                    role = "assistant",
                    content = "No verification is needed.",
                    internalOrigin = "verify_cadence",
                ),
            ),
        )
    }

    @Test
    fun `isInternalHistoryAssistantMessage keeps normal assistants`() {
        assertFalse(
            isInternalHistoryAssistantMessage(
                MessageInfo(
                    role = "assistant",
                    content = "I am AtomCode.",
                ),
            ),
        )
    }

    @Test
    fun `isInternalHistoryAssistantMessage keeps verify cadence assistants with tool calls`() {
        assertFalse(
            isInternalHistoryAssistantMessage(
                MessageInfo(
                    role = "assistant",
                    content = "",
                    internalOrigin = "verify_cadence",
                    toolCalls = listOf(
                        com.atomcode.jetbrains.daemon.ToolCallInfo(
                            id = "t1",
                            name = "bash",
                            arguments = """{"command":"true"}""",
                        ),
                    ),
                ),
            ),
        )
    }

    @Test
    fun `shouldRenderHistoryAssistantText skips empty assistant text with tool calls`() {
        assertFalse(
            shouldRenderHistoryAssistantText(
                MessageInfo(
                    role = "assistant",
                    content = "",
                    internalOrigin = "verify_cadence",
                    toolCalls = listOf(
                        com.atomcode.jetbrains.daemon.ToolCallInfo(
                            id = "t1",
                            name = "bash",
                            arguments = """{"command":"true"}""",
                        ),
                    ),
                ),
            ),
        )
    }
}
