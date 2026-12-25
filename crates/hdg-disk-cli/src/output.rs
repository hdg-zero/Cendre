//! Écriture dans le terminal, sans les séquences d'échappement que peuvent porter les noms affichés.
//!
//! Une étiquette de volume ou un nom de fichier vient parfois d'un tiers. Le JSON, qui échappe déjà
//! ces caractères, passe par `println!`.

macro_rules! out {
    () => { println!() };
    ($($arg:tt)*) => {
        println!("{}", hdg_disk_core::printable(&format!($($arg)*)))
    };
}

macro_rules! err {
    ($($arg:tt)*) => {
        eprintln!("{}", hdg_disk_core::printable(&format!($($arg)*)))
    };
}
