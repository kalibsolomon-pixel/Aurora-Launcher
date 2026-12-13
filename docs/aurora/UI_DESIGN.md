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
- Spacing and size tokens are rems (one rem is the launcher's font size, 16 px
  by default, where the px values below apply), so the layout grows with the
  font size setting. Bevel bands, grooves and the scrollbar gutter stay in
  pixels. The sidebar's saved width is scaled the same way.
- List rows that share a list have one height: the list gives every row the
  first row's height, so a row's second line is always exactly one line.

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
| `ICON_FEATURE` | 72 | Instance art in Home's hero card |
| `CHART_HEIGHT` | 160 | Least height of the playtime chart, which fills its card |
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
- Primary labels use black or white according to the accent's relative
  luminance. Links and managed badges keep the accent hue and adjust
  lightness for contrast against the card or tinted badge.

## Compact windows

- Below `COMPACT_WINDOW` the sidebar shows icons. Widening the window
  restores the user's preferred sidebar width.
- On Home and Overview, Playtime and Quick play stack when their preferred
  widths no longer fit together. The page scrolls so the chart keeps its
  full height. Instance tiles wrap independently.
- Instance actions and tabs can wrap. Below `WORLD_LISTS_WINDOW`, Worlds
  and Servers share one pane with the same switch as Quick play. Each
  list keeps its search text when switching. Server addresses are searchable
  only when visible.
- An empty library explains how to add a world or server in Minecraft.
  A search or filter with no matches offers a reset for that list.

## Customization

The Customization settings page shows the theme color first: square swatches
(Indigo selected by default), a custom hex field, and Dark, Light and Auto.
Everything else Pandora offers sits under a collapsed **Advanced** section:
base theme and theme folder, font and size, sidebar width and icons, Quick Play
page, system title bar, window behaviour on launch, and the privacy toggles.

## Screens

- **Shell:** pages sit in a centred column at most `CONTENT_MAX` (72 rem) wide,
  so wide windows keep content in the middle; cards have `SPACE_4` padding.
- **Sidebar:** 240 to 320 px wide (scaled with the font), so the account
  name fits in full. Each page has a
  `CONTROL_LG` row with a Material Symbol in a raised tile, filled with the
  theme color when the page is open; instances show their art at
  `ICON_SIDEBAR`; Settings and Report bug are symbol buttons beside the logo,
  and the footer holds only the account (an iconized sidebar stacks all three
  in the footer). Logo and name,
  Home, Discover, Skins, Import and Syncing, then
  an Instances section listing every instance (the open one raised; opening
  one also makes it the Home instance), account and settings pinned to the
  bottom.
- **Sidebar labels:** the Modrinth browser is **Discover** while it is the only
  content source (CurseForge stays hidden until Aurora has its own key).
- **Home** replaces Pandora's Quickplay page and is the first sidebar entry. It
  is the launcher's dashboard, after Aurora 2.x's Home, not an instance page:
  a hero card with the Home instance's art (`ICON_FEATURE`), name and chips, its
  Play button and a switcher beside it; below, a Playtime card for all
  instances and a Quick play card of recent worlds (by last played) or servers
  (each address once) from every instance, each row naming and launching its
  instance. The Home instance is the one last opened or switched to, otherwise
  the most recently played. With no instances, Home offers Create instance and
  Import.
- **Instance page:** header card with icon, name, version chips (Minecraft,
  loader, and the installed Aurora Client and Ephemera in the theme color) and
  the Play button; then the page tab bar, full width and `CONTROL_LG` tall with
  equal tabs: Overview, Mods, Resource packs, Shaders, Worlds, Logs, Settings
  (and live game output while it runs). Overview pairs the instance's Playtime
  card with a Quick play card of its five most recent worlds or first five
  servers and "Show all"; Worlds lists every world and every server in two
  cards with search, servers keeping their reorder arrows. Quick play rows are
  raised tiles, darker than the card: icon, name over one detail line, then
  Play or Join. Cards are as tall as their rows and scroll only when they
  outgrow the page.
- **Mods:** one card: title, then Check updates and Add from Modrinth on the
  right; an inset well with search, sort and Enabled first; grooved rows with
  icon, name, Managed badge for Aurora Client and Ephemera, "version · authors",
  then the update action ("Up to date" for current managed mods), delete and
  the toggle. Resource pack file names are shown without Minecraft formatting
  codes. Content without artwork of its own (shader packs ship none) is
  looked up on Modrinth by SHA-1 in the background and shows the project's
  icon, cached under `contentmeta/artwork`; unknown files are asked about
  again after a week.
- **Syncing:** a header card (what syncing does, a new group field, the synced
  folder), then a card per sync group: its name with rename and delete, the
  "New instances join" switch, member chips with an inline editor (a switch per
  instance; an instance is in one group at a time), and a three-column grid of
  shareable folders and files, each a tile with its switch and how it stands
  across the members, plus a field for any other path. Instances in no group
  are listed last.
- **Instance settings:** the middle column opens with Performance mode, a
  tab strip of Efficient, Balanced and Performance with a line on what the
  selected mode does and the memory suggested for this machine, with "Use
  suggestion" while the memory override differs from it. Game window (width,
  height, start in fullscreen) follows the memory fields.
- **Settings window:** opens at three quarters of the display's width and
  four fifths of its height (960 to 1440 by 640 to 1040 px), with a 200 px
  sidebar; the selected page is raised like the main sidebar's selected item,
  and every group is a raised card.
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

The Playtime chart shows the last seven days: played days are raised bars in
the theme color (today lifted and full strength, earlier days a step darker),
each with its time above it; an unplayed day is an empty slot on the baseline;
faint guides mark the busiest day and half of it; weekday names run along the
bottom with "Today" last. The Playtime and Quick play cards are as tall as the
taller of the two, and the chart grows to fill its card.

Instance icons: a custom PNG, any of Google's Material Symbols (over 4,000,
searchable by name, tag and Minecraft words, filterable by category, stored as
`symbol:<name>` and drawn in the theme color), one of the bundled icons, or
the default block. Icons chosen in Aurora 2.x come across with the importer.
Instances without their own icon or a chosen fallback icon show original
16 by 16 pixel block art (grass, stone, sand, nether, planks, end, snow, moss),
picked by a stable hash of the instance name and painted texel by texel so it
stays crisp at any size. Play and Join use a filled play triangle.

Playtime history is kept per UTC day (days since the Unix epoch), the same
buckets Aurora 2.x used, so imported 2.x history and new sessions share one
calendar. A session crossing midnight is split between its days, the running
session counts toward today, and a year of days is kept. A day without play
shows no bar, so it never looks like a short session.
