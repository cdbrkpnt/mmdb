//! Geohash cells for the Geo index: encode/decode, neighbours and
//! coverings. Documents are indexed by the cells they fall in; queries turn
//! a circle or box into a small set of cells and prefix-scan each one. The
//! residual filter re-checks exact geometry, so cell precision only affects
//! how many candidates are fetched, never correctness.

use mmdb_types::Geometry;

const BASE32: &[u8; 32] = b"0123456789bcdefghjkmnpqrstuvwxyz";
/// Precision used for point documents (~150 m cells).
pub const POINT_PRECISION: usize = 7;
/// Maximum cells per covering (documents and queries).
pub const MAX_CELLS: usize = 64;
const EARTH_M_PER_DEG: f64 = 111_320.0;

fn base32_index(c: u8) -> Option<u32> {
    BASE32.iter().position(|b| *b == c.to_ascii_lowercase()).map(|i| i as u32)
}

/// Geohash of (lon, lat) at `precision` characters.
pub fn encode(lon: f64, lat: f64, precision: usize) -> String {
    let (mut lon_lo, mut lon_hi) = (-180.0f64, 180.0f64);
    let (mut lat_lo, mut lat_hi) = (-90.0f64, 90.0f64);
    let lon = lon.clamp(-180.0, 180.0);
    let lat = lat.clamp(-90.0, 90.0);
    let mut out = String::with_capacity(precision);
    let mut bits = 0u32;
    let mut bit = 0;
    let mut even = true;
    while out.len() < precision {
        if even {
            let mid = (lon_lo + lon_hi) / 2.0;
            if lon >= mid {
                bits = (bits << 1) | 1;
                lon_lo = mid;
            } else {
                bits <<= 1;
                lon_hi = mid;
            }
        } else {
            let mid = (lat_lo + lat_hi) / 2.0;
            if lat >= mid {
                bits = (bits << 1) | 1;
                lat_lo = mid;
            } else {
                bits <<= 1;
                lat_hi = mid;
            }
        }
        even = !even;
        bit += 1;
        if bit == 5 {
            out.push(BASE32[bits as usize] as char);
            bits = 0;
            bit = 0;
        }
    }
    out
}

/// Bounding box `((lon_min, lat_min), (lon_max, lat_max))` of a cell.
pub fn decode_bbox(hash: &str) -> Option<((f64, f64), (f64, f64))> {
    let (mut lon_lo, mut lon_hi) = (-180.0f64, 180.0f64);
    let (mut lat_lo, mut lat_hi) = (-90.0f64, 90.0f64);
    let mut even = true;
    for c in hash.bytes() {
        let v = base32_index(c)?;
        for i in (0..5).rev() {
            let b = (v >> i) & 1;
            if even {
                let mid = (lon_lo + lon_hi) / 2.0;
                if b == 1 {
                    lon_lo = mid;
                } else {
                    lon_hi = mid;
                }
            } else {
                let mid = (lat_lo + lat_hi) / 2.0;
                if b == 1 {
                    lat_lo = mid;
                } else {
                    lat_hi = mid;
                }
            }
            even = !even;
        }
    }
    Some(((lon_lo, lat_lo), (lon_hi, lat_hi)))
}

/// Centre of a cell.
pub fn decode(hash: &str) -> Option<(f64, f64)> {
    let (min, max) = decode_bbox(hash)?;
    Some(((min.0 + max.0) / 2.0, (min.1 + max.1) / 2.0))
}

/// Cell size in degrees (lon width, lat height) at a precision.
pub fn cell_size_deg(precision: usize) -> (f64, f64) {
    let total_bits = precision * 5;
    let lon_bits = total_bits.div_ceil(2);
    let lat_bits = total_bits / 2;
    (360.0 / 2f64.powi(lon_bits as i32), 180.0 / 2f64.powi(lat_bits as i32))
}

/// Approximate smallest cell dimension in metres at a precision and latitude.
pub fn cell_min_m(precision: usize, lat: f64) -> f64 {
    let (w, h) = cell_size_deg(precision);
    let w_m = w * EARTH_M_PER_DEG * lat.to_radians().cos().abs().max(0.01);
    let h_m = h * EARTH_M_PER_DEG;
    w_m.min(h_m)
}

/// The 8 neighbours of a cell (fewer at the poles / antimeridian edges).
pub fn neighbors(hash: &str) -> Vec<String> {
    let Some(((lon_lo, lat_lo), (lon_hi, lat_hi))) = decode_bbox(hash) else { return Vec::new() };
    let (w, h) = (lon_hi - lon_lo, lat_hi - lat_lo);
    let (clon, clat) = ((lon_lo + lon_hi) / 2.0, (lat_lo + lat_hi) / 2.0);
    let mut out = Vec::with_capacity(8);
    for dy in [-1.0, 0.0, 1.0] {
        for dx in [-1.0, 0.0, 1.0] {
            if dx == 0.0 && dy == 0.0 {
                continue;
            }
            let lat = clat + dy * h;
            if !(-90.0..=90.0).contains(&lat) {
                continue;
            }
            let mut lon = clon + dx * w;
            if lon > 180.0 {
                lon -= 360.0;
            }
            if lon < -180.0 {
                lon += 360.0;
            }
            let n = encode(lon, lat, hash.len());
            if n != hash && !out.contains(&n) {
                out.push(n);
            }
        }
    }
    out
}

/// Cells covering a lon/lat bounding box at `precision`; `None` if more
/// than `max_cells` would be needed.
pub fn cover_bbox_at(min: (f64, f64), max: (f64, f64), precision: usize, max_cells: usize) -> Option<Vec<String>> {
    let (w, h) = cell_size_deg(precision);
    let cols = ((max.0 - min.0) / w).floor() as usize + 2;
    let rows = ((max.1 - min.1) / h).floor() as usize + 2;
    if cols.saturating_mul(rows) > max_cells * 4 {
        return None;
    }
    let mut out: Vec<String> = Vec::new();
    let mut lat = min.1;
    while lat <= max.1 + h {
        let mut lon = min.0;
        while lon <= max.0 + w {
            let c = encode(lon.min(180.0), lat.min(90.0), precision);
            if !out.contains(&c) {
                // keep only cells that really intersect the box
                if let Some((cmin, cmax)) = decode_bbox(&c) {
                    if cmax.0 >= min.0 && cmin.0 <= max.0 && cmax.1 >= min.1 && cmin.1 <= max.1 {
                        out.push(c);
                    }
                }
            }
            if out.len() > max_cells {
                return None;
            }
            lon += w;
        }
        lat += h;
    }
    Some(out)
}

/// Cover a bbox with at most `max_cells` cells, using the finest precision
/// (up to `max_precision`) that fits.
pub fn cover_bbox(min: (f64, f64), max: (f64, f64), max_precision: usize, max_cells: usize) -> Vec<String> {
    for p in (1..=max_precision).rev() {
        if let Some(c) = cover_bbox_at(min, max, p, max_cells) {
            if !c.is_empty() {
                return c;
            }
        }
    }
    vec![String::new()] // the whole world: an empty prefix matches every cell
}

/// Bounding box of a circle on the sphere, in degrees.
pub fn circle_bbox(center: (f64, f64), radius_m: f64) -> ((f64, f64), (f64, f64)) {
    let dlat = radius_m / EARTH_M_PER_DEG;
    let cos = center.1.to_radians().cos().abs().max(0.01);
    let dlon = radius_m / (EARTH_M_PER_DEG * cos);
    ((center.0 - dlon, (center.1 - dlat).max(-90.0)), (center.0 + dlon, (center.1 + dlat).min(90.0)))
}

/// Cells covering a circle.
pub fn cover_circle(center: (f64, f64), radius_m: f64) -> Vec<String> {
    let (min, max) = circle_bbox(center, radius_m.max(1.0));
    cover_bbox(min, max, POINT_PRECISION, MAX_CELLS)
}

/// Cells a stored geometry is indexed under.
pub fn doc_cells(g: &Geometry) -> Vec<String> {
    match g {
        Geometry::Point(lon, lat) => vec![encode(*lon, *lat, POINT_PRECISION)],
        other => {
            let (min, max) = other.bbox();
            cover_bbox(min, max, POINT_PRECISION, MAX_CELLS)
        }
    }
}

/// Every ancestor prefix of a cell, coarsest first, excluding the cell
/// itself. Coarse document cells (polygon coverings) live at these keys.
pub fn ancestors(cell: &str) -> Vec<String> {
    (0..cell.len()).map(|i| cell[..i].to_string()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn roundtrip_and_neighbors() {
        let h = encode(77.59, 12.97, 7);
        assert_eq!(h.len(), 7);
        let (lon, lat) = decode(&h).unwrap();
        assert!((lon - 77.59).abs() < 0.01 && (lat - 12.97).abs() < 0.01);
        assert_eq!(encode(-0.1278, 51.5074, 5), "gcpvj");
        let n = neighbors("gcpvj");
        assert_eq!(n.len(), 8);
        assert!(n.contains(&"gcpvn".to_string()) && n.contains(&"gcpvh".to_string()));
        let cells = cover_circle((77.59, 12.97), 20_000.0);
        assert!(!cells.is_empty() && cells.len() <= MAX_CELLS);
        // the centre cell is covered by one of the cells (as prefix)
        let center = encode(77.59, 12.97, 7);
        assert!(cells.iter().any(|c| center.starts_with(c.as_str())));
        let poly = Geometry::Polygon(vec![(77.0, 12.0), (78.0, 12.0), (78.0, 13.0), (77.0, 13.0)]);
        let dc = doc_cells(&poly);
        assert!(!dc.is_empty() && dc.len() <= MAX_CELLS);
        assert_eq!(ancestors("abc"), vec!["", "a", "ab"]);
    }
}
