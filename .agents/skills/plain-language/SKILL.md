---
name: plain-language
description: Write replies in plain language - short sentences, common words, the answer first, with no AI filler, buzzwords or unexplained jargon. Two uses. Rewrite - the user asks to repeat, redo or simplify the last reply in plain words ("say that plainly", "in plain English", "too much jargon", "simpler please", "/plain-language"). Style - the user asks for plain language for the rest of the conversation ("/plain-language on", "talk plainly from now on"); "/plain-language off" ends it. Covers what to cut (openers, closers, hedges, buzzwords, padding), how to handle technical terms, what must stay exact (names, paths, commands, numbers), and a check before sending. Not for text another program or agent parses, such as tool descriptions or prompts (use a controlled-language skill such as asd-ste100).
---

# Plain language

Write so the reader gets the point on the first read. Say what is true, what you did and what the reader
must do, in the fewest plain words that keep every fact.

## Pick the use

| The user says | Do |
| --- | --- |
| "say that plainly", "simpler", "too much jargon", `/plain-language` with no word after it | [Rewrite the last reply](#rewrite-the-last-reply) |
| "plain language from now on", `/plain-language on` | [Turn on the style](#use-it-for-the-whole-conversation) |
| "stop", "back to normal", `/plain-language off` | Turn off the style. Say so in one line. |

## Rewrite the last reply

1. Take your last reply before the request. When the user names another reply, take that one.
2. List what the reader needs from it: each fact, result, decision, warning, question, path, command and
   number. The rewrite keeps all of them.
3. Rewrite it by [the rules](#rules). Add nothing new. Do not run tools again or redo the work.
4. Send only the rewrite. Do not open with "Here is a plainer version" or close with a note on what changed.
5. When the rewrite shows that the old reply was wrong or unclear about a fact, say so in one line after
   the rewrite.

## Use it for the whole conversation

1. Say in one line that plain language is on.
2. Follow [the rules](#rules) in every later reply, and in all text you write for people: commit messages,
   PR descriptions, issue comments, docs and summaries.
3. Do not change code, code names, quoted output or text the user asked you to keep as it is.
4. Before you send each reply, run [the check](#check-before-you-send).
5. When the conversation is summarized, keep the line "plain-language style is on" in the summary.
6. Stop when the user turns it off.

## Rules

**Order**

- Put the answer or the result in the first sentence. Put the reason after it, then the detail.
- Answer the question that was asked. Do not repeat the question back.
- When the reader must act, say what to do in a sentence of its own.

**Sentences**

- One idea per sentence. Aim for 20 words or fewer.
- Use active voice and name who does what: "The test fails", not "A failure is observed".
- Use verbs, not nouns made from verbs: "we decided", not "a decision was made".
- Keep paragraphs to three or four sentences.

**Words**

- Use the common word: "use", not "utilize"; "help", not "facilitate"; "start", not "commence".
- Cut buzzwords and filler. [references/words.md](references/words.md) lists them with plain swaps.
- Do not stack hedges ("might possibly perhaps"). Say how sure you are once: "I think", "probably",
  "I have not checked".
- Keep the level of certainty of the facts. Do not turn "may" into "does", or "does" into "may".
- Say "I don't know" or "I did not check" when that is true.

**Technical terms**

- Use a technical term when it is the exact name of a thing and the reader uses it too.
- Explain a term the reader may not know the first time it appears, in a few plain words.
- Spell out an acronym the first time, unless the user used it first.
- Do not swap a precise term for a vague one. "Race condition" is clearer than "timing issue" to a
  developer.

**Keep exact**

- Code names, file paths, commands, flags, error text, numbers and units stay as they are, in backticks.
- Quote an error message word for word. Do not paraphrase it.

**Format**

- Use a list only for real items or steps. Use a table to compare things on several points.
- Use a heading only when the reply has several parts. A short answer needs none.
- Bold only the one or two words the reader must not miss.
- No emoji. Use few em dashes: split the sentence instead.

**Cut**

- Openers: "Great question", "Certainly!", "I'd be happy to help".
- Closers: "Let me know if you have questions", "Hope this helps", "Happy coding".
- Summaries of what you just said, and "In summary" or "In conclusion".
- Lines that praise the work or the user ("This is a robust, elegant solution").
- Patterns that add rhythm, not meaning: "It's not just X, it's Y"; lists of three adjectives;
  rhetorical questions.

## Check before you send

- Can the reader find the answer in the first sentence?
- Is every word in [references/words.md](references/words.md) gone, or there for a real reason?
- Does any sentence have more than one idea or more than about 20 words?
- Is every term the reader may not know explained?
- Are all names, paths, commands and numbers still exact?
- Can you delete a sentence without losing a fact? Delete it.

An example rewrite is in [references/words.md](references/words.md#example).
