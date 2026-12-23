//! Minimal geometry: points and polygons on the WGS84 sphere.

#[derive(Debug, Clone, PartialEq)]
pub enum Geometry {
    /// (longitude, latitude) in degrees.
    Point(f64, f64),
    /// Outer ring as (lon, lat) pairs, closed or not.
    Polygon(Vec<(f64, f64)>),
    LineString(Vec<(f64, f64)>),
}

const EARTH_RADIUS_M: f64 = 6_371_008.8;

impl Geometry {
    pub fn kind(&self) -> &'static str {
        match self {
            Geometry::Point(..) => "Point",
            Geometry::Polygon(_) => "Polygon",
            Geometry::LineString(_) => "LineString",
        }
    }

    pub fn approx_size(&self) -> usize {
        match self {
            Geometry::Point(..) => 16,
            Geometry::Polygon(v) | Geometry::LineString(v) => 4 + v.len() * 16,
        }
    }

    pub fn canonical_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        match self {
            Geometry::Point(x, y) => {
                out.push(0);
                out.extend(x.to_be_bytes());
                out.extend(y.to_be_bytes());
            }
            Geometry::Polygon(v) | Geometry::LineString(v) => {
                out.push(if matches!(self, Geometry::Polygon(_)) { 1 } else { 2 });
                for (x, y) in v {
                    out.extend(x.to_be_bytes());
                    out.extend(y.to_be_bytes());
                }
            }
        }
        out
    }

    /// Representative point (the point itself or the ring centroid).
    pub fn centroid(&self) -> (f64, f64) {
        match self {
            Geometry::Point(x, y) => (*x, *y),
            Geometry::Polygon(v) | Geometry::LineString(v) => {
                if v.is_empty() {
                    return (0.0, 0.0);
                }
                let n = v.len() as f64;
                (v.iter().map(|p| p.0).sum::<f64>() / n, v.iter().map(|p| p.1).sum::<f64>() / n)
            }
        }
    }

    /// Great-circle distance in metres between two (lon, lat) points.
    pub fn haversine_m(a: (f64, f64), b: (f64, f64)) -> f64 {
        let (lon1, lat1) = (a.0.to_radians(), a.1.to_radians());
        let (lon2, lat2) = (b.0.to_radians(), b.1.to_radians());
        let dlat = lat2 - lat1;
        let dlon = lon2 - lon1;
        let h = (dlat / 2.0).sin().powi(2) + lat1.cos() * lat2.cos() * (dlon / 2.0).sin().powi(2);
        2.0 * EARTH_RADIUS_M * h.sqrt().asin()
    }

    /// Distance in metres from this geometry's representative point to `p`.
    pub fn distance_m(&self, p: (f64, f64)) -> f64 {
        Self::haversine_m(self.centroid(), p)
    }

    /// Point-in-polygon with the even-odd rule on the lon/lat plane.
    pub fn contains_point(&self, p: (f64, f64)) -> bool {
        match self {
            Geometry::Point(x, y) => (*x - p.0).abs() < 1e-12 && (*y - p.1).abs() < 1e-12,
            Geometry::LineString(_) => false,
            Geometry::Polygon(ring) => {
                let n = ring.len();
                if n < 3 {
                    return false;
                }
                let mut inside = false;
                let mut j = n - 1;
                for i in 0..n {
                    let (xi, yi) = ring[i];
                    let (xj, yj) = ring[j];
                    if ((yi > p.1) != (yj > p.1)) && (p.0 < (xj - xi) * (p.1 - yi) / (yj - yi + f64::EPSILON) + xi) {
                        inside = !inside;
                    }
                    j = i;
                }
                inside
            }
        }
    }

    pub fn bbox(&self) -> ((f64, f64), (f64, f64)) {
        match self {
            Geometry::Point(x, y) => ((*x, *y), (*x, *y)),
            Geometry::Polygon(v) | Geometry::LineString(v) => {
                let mut min = (f64::MAX, f64::MAX);
                let mut max = (f64::MIN, f64::MIN);
                for (x, y) in v {
                    min.0 = min.0.min(*x);
                    min.1 = min.1.min(*y);
                    max.0 = max.0.max(*x);
                    max.1 = max.1.max(*y);
                }
                (min, max)
            }
        }
    }

    pub fn intersects(&self, other: &Geometry) -> bool {
        let (amin, amax) = self.bbox();
        let (bmin, bmax) = other.bbox();
        let bbox_overlap = amin.0 <= bmax.0 && bmin.0 <= amax.0 && amin.1 <= bmax.1 && bmin.1 <= amax.1;
        if !bbox_overlap {
            return false;
        }
        match (self, other) {
            (Geometry::Point(x, y), g) | (g, Geometry::Point(x, y)) => g.contains_point((*x, *y)) || matches!(g, Geometry::Point(..)),
            _ => true,
        }
    }
}
