//! Textos usados pelo terminal e pela janela.

use crate::Disk;

/// Tamanho legível com vírgula decimal: "1,37 GB".
pub fn bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let (mut v, mut i) = (n as f64, 0);
    while v >= 1000.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    let digits = match v {
        _ if i == 0 => 0,
        v if v >= 100.0 => 0,
        v if v >= 10.0 => 1,
        _ => 2,
    };
    format!("{v:.digits$} {}", UNITS[i]).replace('.', ",")
}
/// Quantidade com a palavra no singular ou no plural.
pub fn plural(n: u64, one: &str, many: &str) -> String {
    format!("{} {}", number(n), if n == 1 { one } else { many })
}
/// Número com ponto de milhar.
pub fn number(n: u64) -> String {
    let digits = n.to_string();
    let mut s = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            s.push('.');
        }
        s.push(c);
    }
    s
}
/// Duração por extenso, para a janela.
pub fn duration(seconds: f64) -> String {
    let t = (seconds + 0.5) as u64;
    let minutes = |n| plural(n, "minuto", "minutos");
    match t {
        0 => "menos de 1 segundo".into(),
        1..60 => plural(t, "segundo", "segundos"),
        60..600 if !t.is_multiple_of(60) => {
            format!("{} e {}", minutes(t / 60), plural(t % 60, "segundo", "segundos"))
        }
        60..3600 => minutes(t / 60),
        _ => format!("{} e {}", plural(t / 3600, "hora", "horas"), minutes(t / 60 % 60)),
    }
}
/// Tempo que falta, arredondado: é uma previsão, e segundos exatos só fariam o número piscar.
pub fn remaining(seconds: f64) -> String {
    if seconds < 5.0 {
        return "Poucos segundos".into();
    }
    let rough = match seconds {
        s if s < 57.5 => plural((s / 5.0).round() as u64 * 5, "segundo", "segundos"),
        s if s < 3570.0 => plural((s / 60.0).round().max(1.0) as u64, "minuto", "minutos"),
        s => {
            let tens = (s / 600.0).round() as u64;
            let hours = plural(tens / 6, "hora", "horas");
            if tens.is_multiple_of(6) { hours } else { format!("{hours} e {} minutos", tens % 6 * 10) }
        }
    };
    format!("Cerca de {rough}")
}
pub fn disk(d: Disk) -> &'static str {
    match d {
        Disk::Ssd => "SSD",
        Disk::Hdd => "HD",
        Disk::Usb => "USB",
        Disk::Net => "rede",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texts() {
        assert_eq!(bytes(1_470_000_000), "1,37 GB");
        assert_eq!(bytes(5), "5 B");
        assert_eq!(plural(1234567, "x", "arquivos"), "1.234.567 arquivos");
        assert_eq!(duration(0.2), "menos de 1 segundo");
        assert_eq!(duration(75.0), "1 minuto e 15 segundos");
        assert_eq!(duration(120.0), "2 minutos");
        assert_eq!(
            [42.0, 58.0, 1990.0, 7300.0, 9000.0]
                .map(|t| remaining(t).trim_start_matches("Cerca de ").to_string()),
            ["40 segundos", "1 minuto", "33 minutos", "2 horas", "2 horas e 30 minutos"]
        );
    }
}
