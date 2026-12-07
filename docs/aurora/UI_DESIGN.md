# Aurora Launcher UI design

Owner decision (2026-12-07): concept **C2 "Split, dark and bevelled"** (mockup:
[UI_MOCKUP.html](UI_MOCKUP.html)). Pandora's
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
- A scrollbar takes a `SCROLLBAR_GUTTER` (12 px, one `SPACE_3`) beside the
  content and never covers it: no track stripe, a 4 px square thumb centred in
  the gutter (6 px while hovered or dragged).
- Artwork (mod, pack, world, server and instance icons) sits in a raised
  square frame, inside its bevel band, so it never runs under or past the
  border (`components::icon_frame`).
- A list row's hover and selection highlight cover exactly the row between its
  grooves: rows carry their own padding, and the list item adds none.
- Scrolling content clips inside its well's bevel, never on it. A list of
  cards splits the `SPACE_3` gap between them, half above and half below each
  card, and insets the list by the same half.

## Sizes

| Token | px | Used for |
| --- | --- | --- |
| `CONTROL_SM` | 24 | Inline row buttons, chips, toggles |
| `CONTROL_MD` | 28 | Toolbar buttons, search fields, tab strip items |
| `CONTROL_LG` | 40 | Primary Play button |
| `ICON_ROW` | 32 | Instance icon in the sidebar, world or server icon in a Quick play row |
| `ICON_LIST` | 48 | Content icon beside two lines of text (mods, resource packs, shaders) |
| `ICON_HERO` | 56 | Instance icon in a page header |
| `CHART_HEIGHT` | 64 | The playtime chart |
| `SCROLLBAR_GUTTER` | 12 | A scrollbar beside scrolling content |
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
| `BEVEL_FRAME` | 6 | The window frame (custom title bar, not maximized or fullscreen) |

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
- **Sidebar labels:** the Modrinth browser is **Discover** while it is the only
  content source (CurseForge stays hidden until Aurora has its own key).
- **Home** replaces Pandora's Quickplay page and is the first sidebar entry. It
  shows the Home instance's overview: the instance last chosen in the sidebar,
  otherwise the most recently played one. Choosing an instance in the sidebar
  makes it the Home instance. With no instances, Home offers Create instance
  and Import.
- **Instance overview:** header card with icon, name, version chips
  (Minecraft, loader, and the installed Aurora Client and Ephemera in the theme
  color) and the Play button; inset tab strip (Overview, Mods, Resource packs,
  Shaders when enabled, Logs, Settings). Below, a Playtime card (total,
  sessions, last played, and the last seven days as bars) beside a wider Quick
  play card with a Worlds | Servers strip, a search field and raised tiles,
  darker than the card: icon, name over one detail line (world mode and date;
  server address, players and ping), then Play or Join. Server rows keep their
  reorder arrows. The card is as tall as its rows and scrolls only when they
  outgrow the page.
- **Mods:** one card: title, then Check updates and Add from Modrinth on the
  right; an inset well with search, sort and Enabled first; grooved rows with
  icon, name, Managed badge for Aurora Client and Ephemera, "version · authors",
  then the update action ("Up to date" for current managed mods), delete and
  the toggle. Resource pack file names are shown without Minecraft formatting
  codes.
- **Settings window:** the selected page is raised like the main sidebar's
  selected item, and every group is a raised card.
- Widgets are not customizable; playtime and quick play are built in.

## Implementation notes

- Themes: `crates/frontend/src/aurora_ui/themes.json`, generated by
  `scripts/gen_aurora_themes.py` from gpui-component's defaults.
- gpui-component re-applies the plain base theme when its registry reloads;
  the frontend observes the registry after it and re-applies Aurora's tint.
- Bevels are painted by `aurora_ui::bevel` as a canvas overlay. Library
  controls (buttons, inputs, selects, switches) get square geometry and theme
  colors everywhere. Aurora owns gpui-component in `third_party/gpui-component`,
  so those controls can be bevelled at the source.

Playtime history is kept per UTC day (days since the Unix epoch), the same
buckets Aurora 2.x used, so imported 2.x history and new sessions share one
calendar. A session crossing midnight is split between its days, the running
session counts toward today, and a year of days is kept. A day without play
shows no bar, so it never looks like a short session.
