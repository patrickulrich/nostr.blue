<!-- Community Spec: Recipes (kind 30023, #nostrcooking / #zapcooking); local archive derived from https://github.com/zapcooking/frontend (src/lib/recipeValidator.ts & src/lib/consts.ts) and nostr.blue protocol parser (2026-12-21). -->
# Community Spec: Nostr Recipes (`kind 30023`)

`community` `addressable` `extends: NIP-23`

The Nostr Recipes convention structures culinary recipes inside standard [NIP-23](23.md) long-form content events (`kind 30023`) using predictable Markdown sections and standardized `#nostrcooking` / `#zapcooking` tag prefixes.

> **Upstream Origin:** Originated by [zapcooking/frontend](https://github.com/zapcooking/frontend) (`src/lib/recipeValidator.ts` and `src/lib/consts.ts`). No standalone `SPEC.md` exists upstream; this document records the interoperable wire format used across Nostr recipe clients.

## Event Tags (`kind 30023`)

| Tag | Required | Repeatable | Format | Description |
|---|---|---|---|---|
| `d` | Yes | No | `["d", "<slug>"]` | Unique recipe identifier. |
| `title` | Yes | No | `["title", "<recipe-name>"]` | Recipe title. |
| `t` | Yes | Yes | `["t", "nostrcooking"]` or `["t", "zapcooking"]` | Required base discovery tag (at least one prefix). |
| `t` | No | Yes | `["t", "nostrcooking-<tag>"]` / `["t", "zapcooking-<tag>"]` | Namespaced category, cuisine, and dietary tags (e.g., `nostrcooking-sourdough`, `nostrcooking-vegan`). |
| `summary` | No | No | `["summary", "<short-summary>"]` | Brief summary shown in recipe cards. |
| `image` | No | Yes | `["image", "<url>"]` | Recipe photograph URL(s); first image is the primary cover. |
| `published_at` | No | No | `["published_at", "<unix-seconds>"]` | Original publication timestamp. |
| `a` (`forked-from`) | No | No | `["a", "30023:<pubkey>:<d>", "<relay>", "forked-from"]` | Attribution lineage link when remixing/forking another chef's recipe (often paired with 80/20 [NIP-57](57.md) `zap` splits). |
| `a` (`soundtrack`) | No | No | `["a", "34139:<pubkey>:<d>", "<relay>", "soundtrack"]` | Optional Kitchen Soundtrack playlist (`34139`), track (`36787`), or radio station (`31237`) attached to the recipe. |
| `e` (`voice-tip`) | No | Yes | `["e", "<event-id-hex>", "<relay>", "voice-tip"]` | Optional [NIP-A0](A0.md) voice kitchen tip (`kind 1222` / `kind 1244`) recorded by the chef or community. |

## Markdown Body Schema

The `content` field is Markdown divided into standardized Level-2 (`## `) sections. **`## Ingredients`** and **`## Directions`** are required for a valid recipe.

```markdown
## Chef's notes

Optional story, tips, or substitution notes.

## Details

- Prep time: 15 minutes
- Cook time: 30 minutes
- Servings: 4

## Ingredients

- 500g bread flour
- 350g warm water
- 10g sea salt

## Directions

1. Whisk flour and water together until no dry bits remain.
2. Rest 30 minutes, then fold in salt.
3. Bake at 240°C until deeply golden.

## Additional Resources

Optional links to companion techniques or videos.
```

### Section Parsing Rules

- **`## Chef's notes`**: Optional free-form Markdown prose.
- **`## Details`**: Optional bulleted `Key: Value` pairs (`- Prep time:`, `- Cook time:`, `- Servings:`).
- **`## Ingredients`**: Required unordered Markdown list (`- <item>`), at least one non-empty item.
- **`## Directions`**: Required ordered Markdown list (`1. <step>`, `2. <step>`, …), supporting multi-line continuations.
- **`## Additional Resources`**: Optional free-form Markdown links or notes.

## Cookbook Collections, Bites & Social Kitchen

- **Cookbooks**: Curated Recipe Cookbooks use [NBIP-01](nbip_01.md) Pinboards (`kind 30067` + `kind 39067` pins pointing to `30023:<pubkey>:<d-tag>` recipe coordinates).
- **PlatedBy ("I Made This!")**: Short-form photo notes (`kind 1`) tagged `["a", "30023:<pubkey>:<d>", "", "plated"]` and `["t", "platedby"]` showcase finished dishes on the recipe detail page.
- **Voice Kitchen Tips**: Audio notes ([NIP-A0](A0.md) `kind 1244` comments / `kind 1222` voice messages) referencing the recipe coordinate with `["t", "kitchen-tip"]` attach spoken technique tips.
- **Recipe Bites**: Short cooking video clips (`kind 22` / `kind 34236` tagged `#nostrcooking` / `#zapcooking` / `#recipebites`) surface in the Recipes Bites shelf.
- **Dinner Parties & Potlucks**: [NBIP-02](nbip_02.md) `kind 31923` calendar events link recipes (`recipe` marker) and claimable `potluck` slots.
- **Private Keepers & My Kitchen**: Encrypted Recipe Keepers, Grocery List, Pantry Inventory, and Weekly Meal Plans sync via [NBIP-04](nbip_04.md) `kind 30078` blobs.
- **Chef Showcases**: Optional public `kind 30078` (`d = "zapcooking-kitchen-page"`) JSON payloads customize chef profile banners and taglines.
