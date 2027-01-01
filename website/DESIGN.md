# Cabin website design guide

This guide records the shared design decisions of cabinpkg.com: what each token
and component is for, and what a page has to do before it ships. The values
live in the code, so read them there:

- [`src/styles/global.css`](src/styles/global.css): colors, type, shadow, focus
- [`src/lib/classes.ts`](src/lib/classes.ts): buttons, badges and surfaces
- [`src/components/ui/`](src/components/ui): the primitives

## Principles

1. **The reader's task comes first.** Someone new to Cabin wants to understand
   it, install it and run something. Someone who knows it wants one fact: a
   manifest key, a version, a dependency line. Put that first and keep it on the
   first screen of a phone.
2. **The product is the decoration.** Real commands, real output and real
   package data carry the pages. Do not add gradients, glass, glow, fake
   terminals, invented figures or motion without a purpose.
3. **Say it once.** Drop a label, caption or icon that repeats its neighbor.
4. **C and C++ stand side by side** in copy, examples and test data.
5. **It works without the extras.** Static HTML carries the content. Scripts
   improve it, and a visitor without them can follow every link that the page
   shows.

The identity is _Steel & Blueprint_: cool surfaces, dark or light, steel blue for
everything interactive, pine for success, the Cabin mark, and hairlines instead
of boxes where a rule is enough.

## Tokens

Use the role, never a raw color or one of Tailwind's own color and text size
names. Those are switched off and produce no style.

| Role                           | Use it for                                                          |
| ------------------------------ | ------------------------------------------------------------------- |
| `canvas`                       | the page                                                            |
| `surface`                      | a panel, a field or a code block on the page                        |
| `surface-raised`               | a chip, or a row or button under the pointer                        |
| `line`                         | a hairline between areas; decoration only                           |
| `line-strong`                  | the edge of a control, at least 3:1 on every surface                |
| `ink`                          | headings, names and values                                          |
| `ink-soft`                     | long prose and descriptions                                         |
| `ink-muted`                    | supporting text                                                     |
| `accent`, `accent-strong`      | filled controls, hover, focus, selection, marks, icons, stage badge |
| `on-accent`                    | text on a filled control                                            |
| `link`                         | links, and the selected item of a list                              |
| `success`, `warning`, `danger` | status, always beside a word that says the same                     |

Every color is written once, as `light-dark(light, dark)`, and the `color-scheme`
of the page picks the value. Without a choice of the reader that is the system's
scheme, also without scripts. [`src/scripts/theme.js`](src/scripts/theme.js)
applies a choice before the first paint. So a new color needs both values, an
image needs to work on both surfaces, and the colors of code are tokens like all
others.

A name that is not a link is `ink`, not `link`. For a status, tint the
background and edge with the same color (`bg-warning/10 border-warning/35`).

### Type

Cabin Variable is the interface font and IBM Plex Mono the font of commands,
versions and figures. Documentation and policies use the local font stacks: a
web font that arrives late would move a linked heading.

| Role                              | Use it for                                            |
| --------------------------------- | ----------------------------------------------------- |
| `text-display`                    | the headline of the home page                         |
| `text-title`                      | the one `h1` of a page                                |
| `text-heading`, `text-subheading` | sections, and panels or groups in them                |
| `text-lead`                       | one introductory paragraph                            |
| `text-body`                       | reading text                                          |
| `text-ui`                         | controls, table cells, code, facts                    |
| `text-caption`                    | a badge or an axis label; not a fact someone came for |

Choose the heading level by structure and the role by importance. Keep flowing
text within 72 characters. Code and tables take the width they need.

### Space, shape and motion

- Space comes from one scale, in pixels at the default font size: 4, 8, 12, 16,
  24, 32, 48, 64 and 96 (Tailwind steps 1, 2, 3, 4, 6, 8, 12, 16 and 24). Use 4
  to 8 inside a control, 8 to 16 between related items, 24 to 32 between groups,
  and 48 to 96 between the sections of a page. The nearer two things belong
  together, the smaller the step.
- `rounded-sm` is for controls and badges, `rounded-md` for panels. Only an
  avatar is round.
- Only something that floats above the page has a shadow (`shadow-popover`).
- Transitions change color or opacity and take 200 ms at most. Movement needs a
  reason and stops under `prefers-reduced-motion`.

## Components

Prefer the native element. A primitive exists where the site repeats itself.

| You need                         | Use                                                        |
| -------------------------------- | ---------------------------------------------------------- |
| to go somewhere                  | a link; `Button` with `href` if it is the page's next step |
| the one main action              | `Button` `primary`, once per view                          |
| an alternative to it             | `Button` `secondary`; `ghost` in toolbars                  |
| a state of a thing               | `Badge` with the tone below                                |
| facts with a name and a value    | `<dl class="fact-list">`                                   |
| one hit in a list of results     | `result-row`, with the matching words in `<mark>`          |
| one version on the account pages | `version-row`                                              |
| a literal line to copy           | `CodeBlock` and a `copy-button`                            |
| something to open and close      | `<details>`, or a button with `aria-expanded`              |
| a menu or panel over the page    | `popoverClass`, with `menu-item` for its entries           |

Badge tones: `success` for verified, `warning` for something that still works
but needs attention (yanked), `danger` for something that failed (rejected),
`muted` for a neutral fact (pending, latest, a feature name), `default` for the
stage of the registry. An error message uses the `danger` colors and
`role="alert"`.

A copy button ([`src/lib/copy.ts`](src/lib/copy.ts)) copies exactly the text
below it, ships hidden, and appears once a script can serve it. It says "Copied"
only after the clipboard has the text. When that fails, it says so, selects the
text and shows how to copy it, above the button and so never over the text.
Nothing moves in either case. The page has one `data-copy-status` region for
screen readers, a polite `role="status"`, because the reader has just acted
there and the focus stays.

Every control has a visible hover, focus, selected and disabled state. The focus
ring is global: do not remove an outline without putting a visible one in its
place.

The search field names what it searches, and a query never moves from packages to
documentation or back without the reader choosing it. A link that starts a
sign-in comes after the visible text that says who can sign in
(`SIGNIN_RESTRICTION`), never with that text only on hover.

Beside a long text, `rail-link` lists its sections or its neighbors and marks the
current one with `aria-current`. A window without room for them gets the same
lists as disclosures above the text.

States of a page or list are different messages, each with a next step:

- **unavailable**: the registry does not publish this yet. Say so, and offer
  what works without it.
- **empty**: there is nothing yet.
- **no match**: repeat the query and offer the whole list.
- **failed**: say what did not work and how to try again. Keep static content.
- **loading**: ship it as hidden content plus a short status, never an empty
  frame. What stands above a list keeps its height, so that the list stays in
  place when its data arrives.

## Layout

- Start with the narrow layout and add columns when the content has room for
  them. Check 320, 375, 768, 1024, 1280 and 1440 pixels.
- Long package names, versions, checksums, URLs and the short samples in
  `CodeBlock` wrap (`wrap-anywhere`). Code in the docs, source files and tables
  scroll inside their own frame. Never hide overflow to fix a page that is too
  wide.
- `container-shell` gives the header, every page and the footer the same edges.
  Text that needs less width is narrowed inside it (`max-w-[72ch]`), so that the
  left edge stays the same from page to page.
- The header sticks only in a window that is wide and high enough for it, and
  scrolls away with the page otherwise. `--header-height` is what it covers: use
  it for whatever sticks under the header. `scroll-padding-top` follows it, so a
  linked heading is never covered.

## Copy

Write short, literal English. Name the action on its button ("Install Cabin").
State only what works at the version and registry stage that the site shows; the
wording for the stage belongs in [`src/lib/constants.ts`](src/lib/constants.ts).
Cabin is inspired by Cargo and not compatible with it, so never imply that
manifests or packages carry over. Leave out metadata that a package does not
have.

## Accessibility

The target is [WCAG 2.2](https://www.w3.org/TR/WCAG22/) AA. `npm run
test:browser` scans the main pages, which finds only part of the problems. Check
the rest by hand:

- text has 4.5:1 contrast, large text and the edges of controls 3:1
- everything works from the keyboard, in reading order, with a visible focus
  that the header does not cover
- targets are at least 24 by 24 pixels, and main actions on a phone 44 high
- nothing important exists only on hover or in a `title`
- the page reflows at 320 pixels and at 200% zoom
- a larger default font size in the browser enlarges everything and breaks
  nothing, so sizes are in `rem`
- changes that the reader did not cause by moving focus are announced

## Review checklist

- [ ] The first screen of a phone answers why the reader came.
- [ ] Only roles from this guide are used. A new one is documented here.
- [ ] Empty, failed, loading and long content were looked at, not only the good
      case.
- [ ] The page works without scripts, and script-only controls stay hidden.
- [ ] Screenshots before and after were compared at phone and desktop width, in
      both themes.
- [ ] Keyboard, focus, contrast and zoom were checked as above.

## References

Cabin's contracts and WCAG decide. Beyond them the guide borrows from
[Carbon](https://carbondesignsystem.com/elements/typography/overview/) (large
type for the landing page and compact type for tasks, the
[spacing steps](https://carbondesignsystem.com/elements/spacing/overview/)) and
[Primer](https://primer.style/product/getting-started/foundations/)
([copy feedback](https://primer.style/product/scenario-patterns/copy/),
[empty states](https://primer.style/product/ui-patterns/empty-states/)). Look
there before inventing a pattern, and do not import their components or mix in
their scales.
