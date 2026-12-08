# Words and phrases to cut

Swap or delete these when you write [plain language](../SKILL.md). Keep one only when it is the exact
word for the thing, such as `robust` in the name of a statistics method.

## Buzzwords

| Instead of | Write |
| --- | --- |
| utilize, leverage, employ | use |
| facilitate, enable | help, let |
| implement (outside code) | do, make, build |
| ensure | make sure, check |
| commence, initiate | start |
| terminate | end, stop |
| endeavor, strive | try |
| ascertain | find out |
| demonstrate, showcase | show |
| delve into, dive into, unpack | look at, explain |
| robust, comprehensive, holistic | say what it handles: "handles empty input and timeouts" |
| seamless, seamlessly | say what works: "no restart needed" |
| crucial, pivotal, vital, paramount | important, or cut it |
| streamline, optimize (outside performance) | simplify, speed up |
| landscape, ecosystem, realm, tapestry | say the thing itself |
| synergy, paradigm, game-changer | cut |
| numerous, a plethora of, a myriad of | many |
| prior to | before |
| subsequent to | after |
| in order to | to |
| due to the fact that | because |
| at this point in time | now |
| in the event that | if |
| with regard to, in terms of | about, for |
| a number of | some, or give the number |
| is able to | can |

## Filler to delete

- "It's worth noting that", "It's important to note that", "Note that"
- "Essentially", "Basically", "Fundamentally", "Ultimately"
- "very", "really", "truly", "incredibly", "extremely", "quite"
- "Let's dive in", "Let's break this down", "Here's the thing"
- "At the end of the day", "When it comes to"
- "As mentioned above", "As we discussed"
- "I hope this helps", "Feel free to", "Don't hesitate to"
- "Absolutely!", "Great question!", "You're absolutely right"

## Example

Before:

> Great question! It's worth noting that the issue you're experiencing is essentially a result of the
> cache layer not being properly invalidated. In order to ensure a seamless experience, I've leveraged
> the existing `invalidate()` utility to implement a robust fix that comprehensively addresses the root
> cause. This should streamline things going forward. Let me know if you have any other questions!

After:

> The page showed old data because the cache was not cleared after a save. I now call `invalidate()`
> after each save, so the page shows the new data.
