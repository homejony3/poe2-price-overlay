/// Maps PoE2 `Item Class` header text to official trade2 `type_filters.filters.category.option` ids.
pub fn trade_category_for_item_class(item_class: &str) -> Option<&'static str> {
    let c = item_class.trim().to_ascii_lowercase();
    match c.as_str() {
        // Weapons
        "bows" | "bow" => Some("weapon.bow"),
        "crossbows" | "crossbow" => Some("weapon.crossbow"),
        "wands" | "wand" => Some("weapon.wand"),
        "sceptres" | "sceptre" => Some("weapon.sceptre"),
        "staves" | "staff" => Some("weapon.staff"),
        "warstaves" | "warstaff" => Some("weapon.warstaff"),
        "quarterstaves" | "quarterstaff" => Some("weapon.warstaff"),
        "spears" | "spear" => Some("weapon.spear"),
        "daggers" | "dagger" => Some("weapon.dagger"),
        "claws" | "claw" => Some("weapon.claw"),
        "flails" | "flail" => Some("weapon.flail"),
        "one hand maces" | "one hand mace" => Some("weapon.onemace"),
        "two hand maces" | "two hand mace" => Some("weapon.twomace"),
        "one hand axes" | "one hand axe" => Some("weapon.oneaxe"),
        "two hand axes" | "two hand axe" => Some("weapon.twoaxe"),
        "one hand swords" | "one hand sword" => Some("weapon.onesword"),
        "two hand swords" | "two hand sword" | "greatswords" | "greatsword" => {
            Some("weapon.twosword")
        }
        "talismans" | "talisman" => Some("weapon.talisman"),
        "traps" | "trap" => Some("weapon.trap"),

        // Armour
        "helmets" | "helmet" => Some("armour.helmet"),
        "body armours" | "body armour" => Some("armour.chest"),
        "gloves" => Some("armour.gloves"),
        "boots" => Some("armour.boots"),
        "shields" | "shield" => Some("armour.shield"),
        "tower shields" | "tower shield" => Some("armour.towershield"),
        "crest shields" | "crest shield" => Some("armour.crestshield"),
        "targes" | "targe" => Some("armour.targe"),
        "bucklers" | "buckler" => Some("armour.buckler"),
        "foci" | "focus" => Some("armour.focus"),
        "quivers" | "quiver" => Some("armour.quiver"),

        // Accessories
        "rings" | "ring" => Some("accessory.ring"),
        "amulets" | "amulet" => Some("accessory.amulet"),
        "belts" | "belt" => Some("accessory.belt"),

        // Jewels / Flasks / Maps
        "jewels" | "jewel" => Some("jewel"),
        "life flasks" | "life flask" => Some("flask.life"),
        "mana flasks" | "mana flask" => Some("flask.mana"),
        "flasks" | "flask" => Some("flask"),
        "charms" | "charm" => Some("flask.charm"),
        "waystones" | "waystone" => Some("map.waystone"),
        "tablets" | "tablet" => Some("map.tablet"),
        "relics" | "relic" => Some("sanctum.relic"),

        _ => None,
    }
}
