"""Generates crates/frontend/src/aurora_ui/themes.json from gpui-component's default themes, so every key stays valid.

Run from the repository root: python scripts/gen_aurora_themes.py
"""
import json
import sys

repo = sys.argv[1] if len(sys.argv) > 1 else '.'
source = json.load(open(f'{repo}/vendor/gpui-component/src/theme/default-theme.json', encoding='utf-8'))
by_mode = {theme['mode']: theme for theme in source['themes']}

ACCENT = '#5c6bc0'
ACCENT_HOVER = '#7482d4'
ACCENT_ACTIVE = '#4a58a6'

common = {
    'primary.background': ACCENT, 'primary.hover.background': ACCENT_HOVER,
    'primary.active.background': ACCENT_ACTIVE, 'primary.foreground': '#ffffff',
    'ring': ACCENT, 'selection.background': '#5c6bc066', 'drag_border': ACCENT,
    'drop_target.background': '#5c6bc01f', 'list.active.border': ACCENT,
    'list.active.background': '#5c6bc033', 'sidebar.primary.background': ACCENT,
    'sidebar.primary.foreground': '#ffffff', 'progress_bar.background': ACCENT,
    'slider.bar.background': ACCENT, 'chart_1': '#9aa6ee', 'chart_2': ACCENT,
    'chart_3': '#4a58a6', 'chart_4': '#3a4687', 'chart_5': '#2c3568',
}

graphite = {
    'background': '#16171d', 'foreground': '#e7e9f1', 'border': '#2a2d38', 'caret': '#e7e9f1',
    'accent.background': '#262934', 'accent.foreground': '#e7e9f1',
    'accordion.background': '#1c1e26', 'group_box.background': '#1c1e26', 'group_box.foreground': '#e7e9f1',
    'muted.background': '#1c1e26', 'muted.foreground': '#8d92a6',
    'popover.background': '#1c1e26', 'popover.foreground': '#e7e9f1',
    'secondary.background': '#262934', 'secondary.hover.background': '#2d303c',
    'secondary.active.background': '#1f212a', 'secondary.foreground': '#e7e9f1',
    'input.border': '#0d0e12', 'list.background': '#16171d', 'list.even.background': '#1a1c23',
    'list.head.background': '#1c1e26', 'table.background': '#16171d', 'table.head.foreground': '#8d92a6',
    'table.row.border': '#2a2d38', 'sidebar.background': '#1c1e26', 'sidebar.accent.background': '#262934',
    'sidebar.accent.foreground': '#e7e9f1', 'sidebar.border': '#0d0e12', 'sidebar.foreground': '#e7e9f1',
    'skeleton.background': '#1c1e26', 'switch.background': '#121318', 'switch.thumb.background': '#c9ccd6', 'slider.thumb.background': '#e7e9f1',
    'tab.background': '#00000000', 'tab.foreground': '#8d92a6', 'tab.active.background': '#262934',
    'tab.active.foreground': '#e7e9f1', 'tab_bar.background': '#121318', 'tab_bar.segmented.background': '#121318',
    'tiles.background': '#1c1e26', 'title_bar.background': '#1c1e26', 'title_bar.border': '#0d0e12',
    'status_bar.background': '#1c1e26', 'status_bar.border': '#0d0e12', 'window.border': '#0d0e12',
    'overlay': '#00000066', 'scrollbar.background': '#00000000', 'scrollbar.thumb.background': '#3a3d4ae6',
    'scrollbar.thumb.hover.background': '#4a4e5e', 'link.foreground': '#9aa6ee',
    'link.hover.foreground': '#b4bdf4', 'link.active.foreground': '#7482d4',
    'description_list_label.background': '#1c1e26', 'description_list_label.foreground': '#e7e9f1',
}

light = {
    'background': '#eef0f5', 'foreground': '#161821', 'border': '#d3d7e1', 'caret': '#161821',
    'accent.background': '#e3e6ed', 'accent.foreground': '#161821',
    'accordion.background': '#f7f8fb', 'group_box.background': '#f7f8fb', 'group_box.foreground': '#161821',
    'muted.background': '#e3e6ed', 'muted.foreground': '#5f6478',
    'popover.background': '#f7f8fb', 'popover.foreground': '#161821',
    'secondary.background': '#ffffff', 'secondary.hover.background': '#f4f5f9',
    'secondary.active.background': '#e3e6ed', 'secondary.foreground': '#161821',
    'input.border': '#c2c7d3', 'list.background': '#eef0f5', 'list.even.background': '#e8ebf1',
    'list.head.background': '#f7f8fb', 'table.background': '#eef0f5', 'table.head.foreground': '#5f6478',
    'table.row.border': '#d3d7e1', 'sidebar.background': '#f7f8fb', 'sidebar.accent.background': '#e3e6ed',
    'sidebar.accent.foreground': '#161821', 'sidebar.border': '#c2c7d3', 'sidebar.foreground': '#161821',
    'skeleton.background': '#e3e6ed', 'switch.background': '#d3d7e1', 'switch.thumb.background': '#ffffff', 'slider.thumb.background': '#ffffff',
    'tab.background': '#00000000', 'tab.foreground': '#5f6478', 'tab.active.background': '#ffffff',
    'tab.active.foreground': '#161821', 'tab_bar.background': '#e3e6ed', 'tab_bar.segmented.background': '#e3e6ed',
    'tiles.background': '#f7f8fb', 'title_bar.background': '#f7f8fb', 'title_bar.border': '#c2c7d3',
    'status_bar.background': '#f7f8fb', 'status_bar.border': '#c2c7d3', 'window.border': '#c2c7d3',
    'overlay': '#00000033', 'scrollbar.background': '#00000000', 'scrollbar.thumb.background': '#b9bfcce6',
    'scrollbar.thumb.hover.background': '#a3aaba', 'link.foreground': '#4a58a6',
    'link.hover.foreground': '#5c6bc0', 'link.active.foreground': '#3a4687',
    'description_list_label.background': '#f7f8fb', 'description_list_label.foreground': '#161821',
}

themes = []
for name, mode, overrides in (('Aurora Graphite', 'dark', graphite), ('Aurora Light', 'light', light)):
    base = json.loads(json.dumps(by_mode[mode]))
    # Keys the schema supports that the default themes leave to fallbacks.
    extra = {'switch.thumb.background'}
    unknown = set(overrides) - set(by_mode['dark']['colors']) - set(by_mode['light']['colors']) - extra
    assert not unknown, unknown
    base['colors'].update(overrides)
    base['colors'].update(common)
    base.update({'name': name, 'is_default': False, 'radius': 0, 'radius.lg': 0})
    themes.append(base)

out = {'name': 'Aurora', 'author': 'Aurora Launcher', 'url': None, 'themes': themes}
with open(f'{repo}/crates/frontend/src/aurora_ui/themes.json', 'w', encoding='utf-8', newline='\n') as file:
    json.dump(out, file, indent=2)
    file.write('\n')
print('ok', [theme['name'] for theme in themes])
