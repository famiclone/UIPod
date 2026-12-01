fn main() {
    for icon in [
        "chess_king.svg",
        "chess_queen.svg",
        "chess_rook.svg",
        "chess_bishop.svg",
        "chess_knight.svg",
        "chess_pawn.svg",
    ] {
        println!("cargo:rerun-if-changed=../../assets/icons/{icon}");
    }
}
