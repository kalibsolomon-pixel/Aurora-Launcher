"""Generates crates/frontend/src/aurora_ui/themes.json from gpui-component's default themes, so every key stays valid.

Run from the repository root: python scripts/gen_aurora_themes.py
"""
import json
import sys

repo = sys.argv[1] if len(sys.argv) > 1 else '.'
source = json.load(open(f'{repo}/third_party/gpui-component/ui/src/theme/default-theme.json', encoding='utf-8'))
by_mode = {theme['mode']: theme for theme in source['themes']}

ACCENT = '#b4e8ba'
ACCENT_HOVER = '#c0edc5'
ACCENT_ACTIVE = '#65d071'

slate = {
    'primary.background': ACCENT, 'primary.hover.background': ACCENT_HOVER,
    'primary.active.background': ACCENT_ACTIVE, 'primary.foreground': '#101e16',
    'ring': ACCENT, 'selection.background': ACCENT + '66', 'drag_border': ACCENT,
    'drop_target.background': ACCENT + '1f', 'list.active.border': ACCENT,
    'list.active.background': ACCENT + '33', 'sidebar.primary.background': ACCENT,
    'sidebar.primary.foreground': '#101e16', 'progress_bar.background': ACCENT,
    'slider.bar.background': ACCENT, 'chart_1': ACCENT, 'chart_2': ACCENT,
    'chart_3': ACCENT_ACTIVE, 'chart_4': '#589b69', 'chart_5': '#336044',
    'background': '#1b2330', 'foreground': '#ecf1fa', 'border': '#3a4859', 'caret': '#ecf1fa',
    'accent.background': '#263140', 'accent.foreground': '#ecf1fa',
    'accordion.background': '#222c3b', 'group_box.background': '#222c3b', 'group_box.foreground': '#ecf1fa',
    'muted.background': '#222c3b', 'muted.foreground': '#b8c6d8',
    'popover.background': '#222c3b', 'popover.foreground': '#ecf1fa',
    'secondary.background': '#263140', 'secondary.hover.background': '#334155',
    'secondary.active.background': '#202a38', 'secondary.foreground': '#ecf1fa',
    'input.border': '#56677e', 'list.background': '#1b2330', 'list.even.background': '#202a38',
    'list.head.background': '#222c3b', 'table.background': '#1b2330', 'table.head.foreground': '#b8c6d8',
    'table.row.border': '#3a4859', 'sidebar.background': '#1b2330', 'sidebar.accent.background': '#263140',
    'sidebar.accent.foreground': '#ecf1fa', 'sidebar.border': '#56677e', 'sidebar.foreground': '#ecf1fa',
    'skeleton.background': '#222c3b', 'switch.background': '#111924', 'switch.thumb.background': '#a6b4c6', 'slider.thumb.background': ACCENT,
    'tab.background': '#00000000', 'tab.foreground': '#b8c6d8', 'tab.active.background': '#263140',
    'tab.active.foreground': '#ecf1fa', 'tab_bar.background': '#111924', 'tab_bar.segmented.background': '#111924',
    'tiles.background': '#222c3b', 'title_bar.background': '#1b2330', 'title_bar.border': '#56677e',
    'status_bar.background': '#222c3b', 'status_bar.border': '#56677e', 'window.border': '#485e59',
    'warning.background': '#f2c14e', 'warning.foreground': '#f2c14e',
    'overlay': '#00000066', 'scrollbar.background': '#00000000', 'scrollbar.thumb.background': '#718399cc',
    'scrollbar.thumb.hover.background': '#98aabd', 'link.foreground': ACCENT,
    'link.hover.foreground': '#c3f0cb', 'link.active.foreground': ACCENT_HOVER,
    'description_list_label.background': '#222c3b', 'description_list_label.foreground': '#ecf1fa',
}

base = by_mode['dark']
# The schema also allows keys that fall back to another color in the default themes.
valid = {'switch.thumb.background'}.union(*(theme['colors'] for theme in by_mode.values()))
unknown = set(slate) - valid
assert not unknown, unknown
base['colors'].update(slate)
base.update({'name': 'Aurora Slate', 'is_default': False, 'radius': 4, 'radius.lg': 10})

out = {'name': 'Aurora', 'author': 'Aurora Launcher', 'url': None, 'themes': [base]}
with open(f'{repo}/crates/frontend/src/aurora_ui/themes.json', 'w', encoding='utf-8', newline='\n') as file:
    json.dump(out, file, indent=2)
    file.write('\n')
print('ok', base['name'])
