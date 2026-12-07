# Aurora Launcher UI design

Owner decision (2026-12-07): concept **C2 "Split, dark and bevelled"**. Pandora's
split layout in dark mode, square geometry, and Aurora Client's gem-facet bevels
(Client `docs/DESIGN_LANGUAGE.md`, "Depth pass" and "Window bevel"). Spacing,
alignment and padding must stay consistent: every value below lives in
`crates/frontend/src/aurora_ui/tokens.rs`, and screens use the tokens, never
ad-hoc numbers.

## Geometry

- Corner radius is 0 everywhere (theme `radius` and `radius.lg`).
- One 4 px grid. Every gap, padding, size and offset is a multiple of 4 px,
  except bevel bands, which are part of an element's own edge.

## Spacing tokens

| Token | px | Used for |
| --- | --- | --- |
| `SPACE_1` | 4 | Icon to label, chip padding, gap inside tight rows |
| `SPACE_2` | 8 | Gap between controls in a row, list row inner padding, sidebar item padding |
| `SPACE_3` | 12 | Card padding, gap between cards, page inset, header to body |
| `SPACE_4` | 16 | Gap between page sections |
| `SPACE_6` | 24 | Large separations (empty states, dialogs) |

Rules:

- A page's content is inset `SPACE_3` from the sidebar and window edges.
- Cards have `SPACE_3` padding and `SPACE_3` gaps between them.
- Rows inside a card are separated by a 2 px groove (dark over light line),
  with `SPACE_2` vertical padding.
- Controls in one row are `SPACE_2` apart and vertically centred.
- Text and controls align on the card's padding edge; nothing is nudged by eye.

## Sizes

| Token | px | Used for |
| --- | --- | --- |
| `CONTROL_SM` | 24 | Inline row buttons, chips, toggles |
| `CONTROL_MD` | 28 | Toolbar buttons, search fields, tab strip items |
| `CONTROL_LG` | 40 | Primary Play button |
| `ICON_ROW` | 28 | Instance or mod icon in a list row |
| `ICON_HERO` | 56 | Instance icon in a page header |
| `SIDEBAR_WIDTH` | 176 | Default sidebar width |

## Bevel

Light comes from the upper left. Each edge is a flat 45° chamfer made of four
trapezoid facets with crisp creases on the corner diagonals.

| Facet | Raised | Inset (sunken) |
| --- | --- | --- |
| Top | white 17% | black 50% |
| Left | white 9% | black 34% |
| Right | black 30% | white 7% |
| Bottom | black 46% | white 13% |

| Band | px | Used for |
| --- | --- | --- |
| `BEVEL_SM` | 2 | Controls up to `CONTROL_MD`, list icons, chips, swatches |
| `BEVEL_MD` | 3 | Cards, primary buttons, header icons |
| `BEVEL_FRAME` | 6 | The window frame |

- Raised: cards, buttons, the selected tab and sidebar item, toggle knobs,
  icons.
- Inset: search and text fields, the tab strip, version chips, charts, toggle
  tracks.
- Cards and primary buttons also cast a soft shadow down and to the right.
- The bevel never exceeds 22% of an element's shorter side, so small controls
  keep a flat face for their text (Client rule).

## Color

- Default theme color: Aurora Client's Indigo `#5C6BC0` on graphite `#16171D`.
- The theme color tints primary buttons, selections, the active tab, badges,
  focus rings, toggles and charts. Faces of accent controls use a vertical
  gradient from the color lifted 15% toward white to the color itself.
- Surfaces: window `#16171D`, sidebar and panels `#1C1E26`, raised faces
  `#262934` to `#2D303C`, wells `#121318`. Text `#E7E9F1`, muted `#8D92A6`.
- Light and Auto modes use the same geometry with a light surface ladder.

## Customization

The Customization settings page shows the theme color first: square swatches
(Indigo selected by default), a custom hex field, and Dark, Light and Auto.
Everything else Pandora offers sits under a collapsed **Advanced** section:
base theme and theme folder, font and size, sidebar width and icons, Quick Play
page, system title bar, window behaviour on launch, and the privacy toggles.

## Screens

- **Sidebar:** logo and name, Discover, Skins, Import, then an Instances
  section listing every instance (selected one raised), account and settings
  pinned to the bottom.
- **Instance overview (home):** header card with icon, name, version chips and
  the Play button; inset tab strip (Overview, Mods, Resource packs, Shaders,
  Worlds, Logs, Settings); a Playtime card (total, sessions, last played) and a
  Quick play card listing worlds and servers with Play and Join.
- **Mods:** one card containing a toolbar (inset search, Check updates, Add)
  and grooved rows with icon, name, managed badge, update action and toggle.
- Widgets are not customizable; playtime and quick play are built in.

Pandora keeps total playtime only. The weekly bar chart in the mockup needs
per-day history, which is a later addition; until then the Playtime card shows
totals.
