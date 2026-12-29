# Aurora Launcher UI design

The Launcher uses Aurora Client's split inspector design from December 17, 2026.
The shared wave mark, Fira Sans type, rounded controls and selection markers
connect the two apps. The Launcher uses its own dark gray-blue canvas and pale
green accent. The earlier [C2 mockup](UI_MOCKUP.html) records the original design.

## Color and type

| Role | Default |
| --- | --- |
| Window and sidebar | #1B2330 |
| Group surface | #263140 |
| Recessed field and segmented track | #111924 |
| Accent | #B4E8BA |
| Main text | #ECF1FA |
| Supporting text | #B8C6D8 |

Aurora Slate is the only bundled theme. The Launcher ignores legacy mode
preferences and follows the same dark palette on every system. Custom dark
themes, font choices and explicit accent colors still apply. The text on a
filled action uses the higher contrast of black and white. Small labels and
focus markers use an accent adjusted for contrast against the surface.

The default size is 16 px. Use Fira Sans Regular for body text, Medium for
controls and SemiBold for headings. The bundled files come from the Client's
font assets and include the [SIL Open Font License](../../assets/fonts/fira-sans/OFL.txt).

## Geometry

- Use a 10 px outer radius, 7 px groups and 4 px fields. The window frame
  follows the accent at low opacity and disappears when maximized or fullscreen.
- Use capsules for actions, switches and segmented choices. Mark a selected
  page tab with an underline. Mark a selected sidebar item with a short
  vertical stroke over a tinted fill.
- Space elements on a 4 px grid. Layout sizes use rems so they scale with
  the font. Borders, corner radii and the scrollbar gutter stay in pixels.
- Give list rows a consistent height and truncate long secondary labels.

## Controls and motion

Settings fields share a right edge. Dropdowns use the trigger width and keep
space for the checkmark. In short windows, the options scroll within the
available space above or below the field.

Switches use one spring for thumb position, track and thumb colors. Dropdowns
ease into place over 120 ms. Vertical wheel steps ease out over 125 ms and
reverse immediately. Pixel gestures, fractional wheel input and scrollbar
drags stay direct.

Page and tab changes reveal the incoming content over 135 ms. Keep text and
controls stationary. Selection highlights ease toward the latest choice without
bouncing, and tab markers expand by just 3 px at each end. Data refreshes
should never replay a transition. Honor GPUI's reduced motion setting throughout.

## Spacing tokens

| Token | px | Used for |
| --- | --- | --- |
| `SPACE_1` | 4 | Icon to label, chip padding, gap inside tight rows |
| `SPACE_2` | 8 | Gap between controls in a row, list row inner padding, sidebar item padding |
| `SPACE_3` | 12 | Gap between cards, page inset, header to body |
| `SPACE_4` | 16 | Card padding and gap between page sections |
| `SPACE_6` | 24 | Large separations (empty states, dialogs) |

Use one hairline between rows. Leave space for the scrollbar inside the
content inset. Keep pixel art square and clip preview images to their
container's curve.

## Sizes

| Token | px | Used for |
| --- | --- | --- |
| `CONTROL_SM` | 24 | Inline row buttons, chips, toggles |
| `CONTROL_MD` | 28 | Toolbar buttons, search fields, tab strip items |
| `CONTROL_LG` | 40 | Primary Play button |
| `SETTINGS_FIELD` | 208 | Preferred width for Settings dropdowns and numeric fields |
| `ICON_ROW` | 32 | Instance icon in the sidebar, world or server icon in a Quick play row |
| `ICON_LIST` | 48 | Content icon beside two lines of text (mods, resource packs, shaders) |
| `ICON_HERO` | 56 | Instance icon in a page header |
| `ICON_FEATURE` | 72 | Instance art in Home's hero card |
| `CHART_HEIGHT` | 160 | Least height of the playtime chart, which fills its card |
| `SCROLLBAR_GUTTER` | 12 | A scrollbar beside scrolling content |
| Sidebar width | 280 | Default width before scaling |

## Compact windows

- Below `COMPACT_WINDOW` the sidebar shows icons. Widening the window
  restores the user's preferred sidebar width.
- On Home and Overview, Playtime and Quick play stack when their preferred
  widths no longer fit together. The page scrolls so the chart keeps its
  full height.
- Instance actions and tabs can wrap. Below `WORLD_LISTS_WINDOW`, Worlds
  and Servers share one pane with the same switch as Quick play. Each
  list keeps its search text when switching. Server addresses are searchable
  only when visible.
- An empty library explains how to add a world or server in Minecraft.
  A search or filter with no matches offers a reset for that list.

## Customization

Customization shows circular presets, a hex input with a color preview
and sliders for hue, saturation and brightness. The controls can wrap below
their labels. Advanced options include dark base themes, fonts and window
behavior. On startup and when you click **Open theme folder**, Aurora adds
a README.txt with a working dark theme example if the guide is missing.
Place JSON files directly in this folder and reopen Settings to refresh
the **Base theme** list.

## Branding

The white Aurora mark in `assets/images/aurora.svg` is shared with Aurora Client.
Use the shared SVG element in the launcher so GPUI smooths the edges at each
display scale. The sidebar, Settings and Home use this element.
The launcher uses the same graphite app icon as Aurora Client.
Run `python package/create_icons.py` with Pillow and resvg-py 0.5.0 to rebuild
the embedded PNG, platform SVGs, Windows ICO, Linux PNGs and macOS ICNS.

## Screens

- **Shell** — Center the content in a column up to 84 rem wide.
- **Sidebar** — Keep the white Aurora mark and utility buttons above navigation and
  the account at the bottom. Pages use unframed Material Symbols. Instances
  show their own artwork. Opening an instance also selects it for Home.
- **Sidebar labels:** the Modrinth browser is **Discover** while it is the only
  content source (CurseForge stays hidden until Aurora has its own key).
- **Home** replaces Pandora's Quickplay page and is the first sidebar entry. It
  cycles through eight Aurora Client panoramas on the welcome screen and behind
  the launch controls. Start at a random scene and advance on each visit or
  every 30 seconds while active. With reduced motion, change only on visits.
  The banner shows the Home instance's art (`ICON_FEATURE`), name and chips, its
  Play button and a switcher beside it; below, a Playtime card for all
  instances and a Quick play card of recent worlds (by last played) or servers
  (each address once) from every instance, each row naming and launching its
  instance. The Home instance is the one last opened or switched to, otherwise
  the most recently played. With no instances, Home offers Create instance and
  Import.
- **Import** offers Prism Launcher, Modrinth App, MultiMC, ATLauncher, Lunar Client,
  Dawn Client (formerly Feather Client), OneClient and modpack files. Lunar and
  legacy Feather import version-specific mods. Dawn and OneClient import game
  files stored in individual profiles. Shared game
  directories and client accounts stay untouched. The launcher no longer checks for
  Aurora 2.x data at startup.
- **Instance page:** header card with icon, name, version chips (Minecraft,
  loader, and the installed Aurora Client and Ephemera in the theme color) and
  the Play button; then the page tab bar, full width and `CONTROL_LG` tall with
  equal tabs: Overview, Mods, Resource packs, Shaders, Worlds & servers, Screenshots, Logs, Settings
  (and live game output while it runs). Overview pairs the instance's Playtime
  card with a Quick play card of its five most recent worlds or first five
  servers and "Show all"; Worlds lists every world and every server in two
  cards with search, servers keeping their reorder arrows. Quick play rows are
  recessed rows: icon, name over one detail line, then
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
- **Settings** — The sidebar and detail pane scroll independently. Each
  group has an accent heading and a divider inside its outline.

## Implementation notes

- Themes: `crates/frontend/src/aurora_ui/themes.json`, generated by
  `scripts/gen_aurora_themes.py` from gpui-component's defaults.
- gpui-component re-applies the plain base theme when its registry reloads;
  the frontend observes the registry after it and re-applies Aurora's tint.
- The shared components and geometry live in crates/frontend/src/aurora_ui.
  The Launcher's copy of gpui-component supplies the native button, input,
  switch and slider styles.

The seven-day Playtime chart uses rounded bars in the theme color
(today at full strength, earlier days muted),
each with its time above it; an unplayed day is an empty slot on the baseline;
faint guides mark the busiest day and half of it; weekday names run along the
bottom with "Today" last. The Playtime and Quick play cards are as tall as the
taller of the two, and the chart grows to fill its card.

Instance icons: a custom PNG, any of Google's Material Symbols (over 4,000,
searchable by name, tag and Minecraft words, filterable by category, stored as
`symbol:<name>` and drawn in the theme color), one of the bundled icons, or
the default block.
Instances without their own icon or a chosen fallback icon show original
16 by 16 pixel block art (grass, stone, sand, nether, planks, end, snow, moss),
picked by a stable hash of the instance name and painted texel by texel so it
stays crisp at any size. Play and Join use a filled play triangle.

Playtime history is kept per UTC day (days since the Unix epoch), the same
buckets Aurora 2.x used, so imported 2.x history and new sessions share one
calendar. A session crossing midnight is split between its days, the running
session counts toward today, and a year of days is kept. A day without play
shows no bar, so it never looks like a short session.
