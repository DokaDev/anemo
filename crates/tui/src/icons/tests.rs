use anemo_core::sensor::Group;

use super::Icons;

const GROUPS: [Group; 6] =
    [Group::CpuPerformance, Group::CpuEfficiency, Group::Gpu, Group::Storage, Group::Battery, Group::Other];

fn every(icons: Icons) -> Vec<&'static str> {
    let mut all = vec![
        icons.overview(),
        icons.sensors(),
        icons.curve(),
        icons.fans(),
        icons.fan_chart(),
        icons.hottest(),
        icons.machine(),
        icons.keys(),
        icons.auto(),
        icons.held(),
        icons.taking(),
        icons.alert(),
        icons.hot(),
        icons.mouse(),
        icons.read_only(),
    ];
    all.extend(GROUPS.map(|g| icons.group(g)));
    all
}

#[test]
fn without_icons_every_one_is_empty() {
    assert!(every(Icons::NONE).iter().all(|i| i.is_empty()));
}

#[test]
fn each_icon_is_one_nerd_font_glyph_and_a_space() {
    for icon in every(Icons::NERD) {
        let chars: Vec<char> = icon.chars().collect();
        assert_eq!(chars.len(), 2, "{icon:?}");
        // The Material Design icons sit in the supplementary private use area.
        assert!(('\u{F0000}'..='\u{F1AF0}').contains(&chars[0]), "{icon:?}");
        assert_eq!(chars[1], ' ');
    }
}

#[test]
fn every_group_has_its_own_icon() {
    let mut icons: Vec<&str> = GROUPS.map(|g| Icons::NERD.group(g)).to_vec();
    icons.sort();
    icons.dedup();
    assert_eq!(icons.len(), GROUPS.len());
}
