fn main() {
    for icon in [
        "cards_spades.svg",
        "cards_clubs.svg",
        "cards_hearts.svg",
        "cards_diamonds.svg",
    ] {
        println!("cargo:rerun-if-changed=../../assets/icons/{icon}");
    }
}
