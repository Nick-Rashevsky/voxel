use crate::i18n::{localized_format, tr};
use crate::{
    dicom::Frame,
    image_view::ImageView,
    oblique::ObliqueField,
    volume::{Plane, Volume},
};
use eframe::egui::*;
use glam::Vec3;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Tool {
    Idle,
    #[default]
    Scroll,
    Length,
    Angle,
    Cobb,
    Ellipse,
    Outline,
    Hu,
    Pan,
    Zoom,
    Loupe,
    WindowLevel,
    RotateImage,
}

impl Tool {
    pub fn label(self) -> &'static str {
        match self {
            Self::Idle => "",
            Self::Scroll => tr("Прокрутка", "Scroll"),
            Self::Length => tr("Длина", "Length"),
            Self::Angle => tr("Угол", "Angle"),
            Self::Cobb => tr("Угол Кобба", "Cobb angle"),
            Self::Ellipse => tr("Эллипс", "Ellipse"),
            Self::Outline => tr("Контур", "Outline"),
            Self::Hu => "HU",
            Self::Pan => tr("Смещение", "Pan"),
            Self::Zoom => tr("Масштаб", "Zoom"),
            Self::Loupe => tr("Лупа", "Loupe"),
            Self::WindowLevel => tr("Окно и уровень", "Window and level"),
            Self::RotateImage => tr("Свободный поворот", "Free rotation"),
        }
    }

    pub fn help(self) -> &'static str {
        match self {
            Self::Idle => "",
            Self::WindowLevel => tr(
                "Тяните по горизонтали для ширины окна и по вертикали для уровня",
                "Drag horizontally for window width and vertically for level",
            ),
            Self::Scroll => tr(
                "Перетаскивайте вверх или вниз для смены среза",
                "Drag up or down to change slices",
            ),
            Self::Length => tr(
                "Проведите линию между двумя точками",
                "Draw a line between two points",
            ),
            Self::Angle => tr(
                "Три щелчка: первая точка, вершина, вторая точка",
                "Click the first point, the vertex, then the second point",
            ),
            Self::Cobb => tr(
                "Четыре щелчка: две точки вдоль каждой из двух замыкательных пластинок",
                "Click two points along each of the two endplates",
            ),
            Self::Ellipse => tr(
                "Обведите эллипс для расчёта площади и статистики HU",
                "Draw an ellipse to calculate area and HU statistics",
            ),
            Self::Outline => tr(
                "Нарисуйте замкнутый контур для расчёта площади и статистики HU",
                "Draw a closed outline to calculate area and HU statistics",
            ),
            Self::Hu => tr(
                "Щёлкните по изображению для измерения плотности",
                "Click the image to measure density",
            ),
            Self::Pan => tr("Перетаскивайте изображение", "Drag the image to move it"),
            Self::Zoom => tr(
                "Тяните вверх для приближения, вниз для отдаления",
                "Drag up to zoom in or down to zoom out",
            ),
            Self::Loupe => tr(
                "Наведите указатель на участок снимка",
                "Point at a region to magnify it",
            ),
            Self::RotateImage => tr(
                "Перетаскивайте снимок вокруг его центра",
                "Drag around the center of the image",
            ),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[derive(serde::Serialize, serde::Deserialize)]
pub enum Slice {
    Source(usize),
    Mpr(Plane, i32),
    Oblique(Plane, u64, i32),
}

pub enum Image<'a> {
    Source(&'a Frame, Option<(&'a Volume, f32)>),
    Mpr(&'a Volume, Plane, f32, f32),
    Oblique(&'a Volume, ObliqueField, Vec3, f32),
}

impl Image<'_> {
    fn extent(&self) -> (Vec2, bool) {
        match self {
            Self::Source(frame, _) => {
                let [x, y] = frame.spacing.unwrap_or([1.0; 2]);
                (
                    vec2(
                        x * frame.dimensions[0] as f32,
                        y * frame.dimensions[1] as f32,
                    ),
                    frame.spacing.is_some(),
                )
            }
            Self::Mpr(volume, plane, ..) => {
                let (u, v, _, _) = plane.axes();
                let span = volume.high - volume.low;
                (vec2(span[u], span[v]), true)
            }
            Self::Oblique(_, field, ..) => (field.extent.into(), true),
        }
    }

    pub fn calibrated(&self) -> bool {
        match self {
            Self::Source(frame, _) => frame.hu,
            Self::Mpr(volume, ..) | Self::Oblique(volume, ..) => {
                volume.slices.iter().any(|slice| slice.hu)
            }
        }
    }

    fn hu(&self, point: Pos2) -> Option<f32> {
        match self {
            Self::Source(frame, slab) => {
                let [w, h] = frame.dimensions;
                let x = ((point.x * w as f32).floor() as usize).min(w - 1);
                let y = ((point.y * h as f32).floor() as usize).min(h - 1);
                if let Some((volume, thickness)) = slab
                    && let Some(geometry) = frame.geometry
                {
                    let normal = geometry.column.cross(geometry.row).normalize();
                    volume.slab_hu(geometry.pixel_center(x, y), normal, *thickness)
                } else {
                    frame.hu_at(x, y)
                }
            }
            Self::Mpr(volume, plane, position, thickness) => volume.slab_hu(
                volume.mpr_point(*plane, *position, point.x, point.y),
                Vec3::AXES[plane.axes().2],
                *thickness,
            ),
            Self::Oblique(volume, field, cross, thickness) => volume.slab_hu(
                field.point(*cross, point.x, point.y),
                field.normal,
                *thickness,
            ),
        }
    }

    fn samples(&self) -> ([usize; 2], f32, bool) {
        match self {
            Self::Source(frame, _) => (frame.dimensions, 0.5, false),
            Self::Mpr(volume, plane, ..) => (volume.mpr_size(*plane), 0.0, true),
            Self::Oblique(volume, field, ..) => (field.size(volume, 768), 0.0, true),
        }
    }
}

#[derive(Clone, PartialEq, Debug)]
pub enum Mark {
    Length(Pos2, Pos2),
    Angle(Pos2, Pos2, Pos2),
    Cobb([Pos2; 4]),
    Arrow(Pos2, Pos2),
    Text(Pos2, String),
    Ellipse(Pos2, Pos2),
    Outline(Vec<Pos2>),
    Point(Pos2),
}

pub struct Drawing {
    pub slice: Slice,
    start: Pos2,
    end: Pos2,
    points: Vec<Pos2>,
}

impl Drawing {
    pub fn new(slice: Slice, start: Pos2) -> Self {
        Self {
            slice,
            start,
            end: start,
            points: vec![start],
        }
    }

    pub fn update(&mut self, tool: Tool, point: Pos2, view: ImageView) {
        self.end = point;
        if tool == Tool::Outline
            && self.points.len() < 2048
            && view
                .to_screen(point)
                .distance(view.to_screen(*self.points.last().unwrap()))
                >= 2.5
        {
            self.points.push(point);
        }
    }

    pub fn mark(&self, tool: Tool) -> Option<Mark> {
        match tool {
            Tool::Length if self.start.distance(self.end) > 0.001 => {
                Some(Mark::Length(self.start, self.end))
            }
            Tool::Ellipse
                if {
                    let size = (self.start - self.end).abs();
                    size.x > 0.002 && size.y > 0.002
                } =>
            {
                Some(Mark::Ellipse(self.start, self.end))
            }
            Tool::Outline if self.points.len() >= 3 => Some(Mark::Outline(self.points.clone())),
            _ => None,
        }
    }
}

#[derive(Clone)]
pub struct Annotation {
    pub caliper: bool,
    pub slice: Slice,
    pub mark: Mark,
    pub label: String,
    pub detail: String,
    pub label_offset: Vec2,
}

#[derive(Default)]
struct Statistics {
    count: usize,
    mean: f64,
    m2: f64,
    min: f32,
    max: f32,
}

impl Statistics {
    fn add(&mut self, value: f32) {
        if self.count == 0 {
            self.min = value;
            self.max = value;
        }
        self.count += 1;
        let difference = f64::from(value) - self.mean;
        self.mean += difference / self.count as f64;
        self.m2 += difference * (f64::from(value) - self.mean);
        self.min = self.min.min(value);
        self.max = self.max.max(value);
    }
}

fn cobb_degrees(points: [Pos2; 4], extent: Vec2) -> Option<f32> {
    let [a, b, c, d] = points;
    let left_to_right = |v: Vec2| {
        if v.x < 0.0 || (v.x == 0.0 && v.y < 0.0) {
            -v
        } else {
            v
        }
    };
    let upper = left_to_right((b - a) * extent);
    let lower = left_to_right((d - c) * extent);
    if upper.length_sq() <= 1.0e-8 || lower.length_sq() <= 1.0e-8 {
        return None;
    }
    Some(
        (upper.x * lower.y - upper.y * lower.x)
            .abs()
            .atan2(upper.dot(lower))
            .to_degrees(),
    )
}

impl Annotation {
    pub fn new(slice: Slice, mark: Mark, image: &Image<'_>) -> Option<Self> {
        let (extent, millimeters) = image.extent();
        let unit = if millimeters { tr("мм", "mm") } else { "px" };
        let mut detail = String::new();
        let label = match &mark {
            Mark::Length(a, b) => format!("{:.2} {unit}", ((*a - *b) * extent).length()),
            Mark::Angle(a, vertex, b) => {
                let va = (*a - *vertex) * extent;
                let vb = (*b - *vertex) * extent;
                if va.length_sq() <= 1.0e-8 || vb.length_sq() <= 1.0e-8 {
                    return None;
                }
                let degrees = (va.x * vb.y - va.y * vb.x)
                    .abs()
                    .atan2(va.dot(vb))
                    .to_degrees();
                format!("{degrees:.1}°")
            }
            Mark::Cobb(points) => {
                let degrees = cobb_degrees(*points, extent)?;
                detail = tr(
                    "Угол между двумя замыкательными пластинками",
                    "Angle between the two endplates",
                )
                .into();
                format!("{degrees:.1}° · {}", Tool::Cobb.label())
            }
            Mark::Arrow(_, _) => String::new(),
            Mark::Text(_, text) => text.clone(),
            Mark::Point(p) => format!("{:.1} HU", image.hu(*p)?),
            shape => {
                let stats = rasterize(shape, image);
                let area = match shape {
                    Mark::Ellipse(a, b) => {
                        let size = (*a - *b).abs() * extent;
                        std::f32::consts::FRAC_PI_4 * size.x * size.y
                    }
                    Mark::Outline(_) => outline_area(shape) * extent.x * extent.y,
                    _ => unreachable!(),
                };
                if stats.count > 0 {
                    detail = localized_format!(
                        "Среднее {:.1} HU\nМин. {:.1} · макс. {:.1} HU\nσ {:.1} HU · {} отсчётов",
                        "Mean {:.1} HU\nMin {:.1} · max {:.1} HU\nσ {:.1} HU · {} samples",
                        stats.mean,
                        stats.min,
                        stats.max,
                        (stats.m2 / stats.count as f64).sqrt(),
                        stats.count
                    );
                    format!("{area:.2} {unit}² · {:.1} HU", stats.mean)
                } else {
                    format!("{area:.2} {unit}²")
                }
            }
        };
        Some(Self {
            slice,
            mark,
            label,
            detail,
            caliper: false,
            label_offset: LABEL_OFFSET,
        })
    }
}

fn outline_area(mark: &Mark) -> f32 {
    let Mark::Outline(points) = mark else {
        return 0.0;
    };
    let low = points.iter().map(|p| p.y).fold(1.0_f32, f32::min);
    let high = points.iter().map(|p| p.y).fold(0.0_f32, f32::max);
    let mut levels: Vec<f32> = points.iter().map(|p| p.y).collect();
    // Include vertices so a narrow contour is not lost between sampling levels.
    levels.extend((1..512).map(|i| low + (high - low) * i as f32 / 512.0));
    levels.sort_unstable_by(f32::total_cmp);
    let mut ranges = Vec::new();
    levels
        .windows(2)
        .filter(|edge| edge[0] < edge[1])
        .map(|edge| {
            row_ranges(mark, (edge[0] + edge[1]) * 0.5, &mut ranges);
            (edge[1] - edge[0])
                * ranges
                    .chunks_exact(2)
                    .map(|pair| pair[1] - pair[0])
                    .sum::<f32>()
        })
        .sum()
}

fn row_ranges(mark: &Mark, y: f32, ranges: &mut Vec<f32>) {
    ranges.clear();
    match mark {
        Mark::Ellipse(a, b) => {
            let center = a.lerp(*b, 0.5);
            let radius = (*a - *b).abs() * 0.5;
            let y = (y - center.y) / radius.y;
            if y.abs() <= 1.0 {
                let width = radius.x * (1.0 - y * y).sqrt();
                ranges.extend([center.x - width, center.x + width]);
            }
        }
        Mark::Outline(points) => {
            let mut previous = points[points.len() - 1];
            for &p in points {
                if (previous.y > y) != (p.y > y) {
                    ranges.push(
                        previous.x + (y - previous.y) * (p.x - previous.x) / (p.y - previous.y),
                    );
                }
                previous = p;
            }
            ranges.sort_unstable_by(f32::total_cmp);
        }
        _ => {}
    }
}

fn rasterize(mark: &Mark, image: &Image<'_>) -> Statistics {
    let mut stats = Statistics::default();
    if !image.calibrated() {
        return stats;
    }
    let ([width, height], offset, covers_centers) = image.samples();
    let dx = if covers_centers {
        (width - 1) as f32
    } else {
        width as f32
    };
    let dy = if covers_centers {
        (height - 1) as f32
    } else {
        height as f32
    };
    let mut ranges = Vec::new();
    for y in 0..height {
        let y = (y as f32 + offset) / dy;
        row_ranges(mark, y, &mut ranges);
        for range in ranges.chunks_exact(2) {
            let start = (range[0] * dx - offset).ceil().max(0.0) as usize;
            let stop = ((range[1] * dx - offset).floor() + 1.0).max(0.0) as usize;
            for x in start..stop.min(width) {
                if let Some(value) = image.hu(pos2((x as f32 + offset) / dx, y)) {
                    stats.add(value);
                }
            }
        }
    }
    stats
}

pub fn paint(painter: &Painter, view: ImageView, mark: &Mark, color: Color32) -> Pos2 {
    let stroke = Stroke::new(1.5_f32, color);
    let to_screen = |p| view.to_screen(p);
    match mark {
        Mark::Angle(a, v, b) => {
            let [a, v, b] = [*a, *v, *b].map(to_screen);
            painter.add(Shape::line(vec![a, v, b], stroke));
            for point in [a, v, b] {
                painter.circle_filled(point, 2.8, color);
            }
            v
        }
        Mark::Cobb(points) => {
            let [a, b, c, d] = points.map(to_screen);
            painter.line_segment([a, b], stroke);
            painter.line_segment([c, d], stroke);
            for point in [a, b, c, d] {
                painter.circle_filled(point, 2.8, color);
            }
            a.lerp(b, 0.5)
        }
        Mark::Arrow(a, b) => {
            let [a, b] = [*a, *b].map(to_screen);
            let direction = (b - a).normalized();
            let side = vec2(-direction.y, direction.x);
            let size = (b - a).length().min(12.0) * 0.85;
            painter.line_segment([a, b], stroke);
            painter.add(Shape::line(
                vec![
                    b - direction * size + side * size * 0.45,
                    b,
                    b - direction * size - side * size * 0.45,
                ],
                stroke,
            ));
            b
        }
        Mark::Text(point, _) => {
            let point = to_screen(*point);
            painter.circle_filled(point, 2.7, color);
            point
        }
        Mark::Length(start, end) => {
            let [a, b] = [*start, *end].map(to_screen);
            painter.line_segment([a, b], stroke);
            painter.circle_filled(a, 2.8, color);
            painter.circle_filled(b, 2.8, color);
            a.lerp(b, 0.5)
        }
        Mark::Ellipse(start, end) => {
            let rect = Rect::from_two_pos(*start, *end);
            let path = (0..64)
                .map(|point| {
                    let angle = std::f32::consts::TAU * point as f32 / 64.0;
                    to_screen(rect.center() + Vec2::angled(angle) * (rect.size() * 0.5))
                })
                .collect();
            painter.add(Shape::convex_polygon(
                path,
                color.gamma_multiply(0.09),
                stroke,
            ));
            to_screen(rect.center_top())
        }
        Mark::Outline(points) => {
            painter.add(Shape::closed_line(
                points.iter().copied().map(to_screen).collect(),
                stroke,
            ));
            to_screen(points[0])
        }
        Mark::Point(point) => {
            let center = to_screen(*point);
            painter.circle_stroke(center, 4.0, stroke);
            painter.line_segment([center - vec2(7.0, 0.0), center + vec2(7.0, 0.0)], stroke);
            painter.line_segment([center - vec2(0.0, 7.0), center + vec2(0.0, 7.0)], stroke);
            center
        }
    }
}

pub const LABEL_OFFSET: Vec2 = vec2(20.0, -25.0);

pub fn paint_label(
    ui: Option<&Ui>,
    painter: &Painter,
    id: Id,
    anchor: Pos2,
    label: &str,
    offset: &mut Vec2,
    color: Color32,
) -> Option<Rect> {
    if label.is_empty() {
        return None;
    }
    let galley = painter.layout_no_wrap(label.into(), FontId::proportional(11.0), color);
    let clip = painter.clip_rect();
    let size = galley.size() + vec2(10.0, 5.0);
    let label_rect = |offset: Vec2| {
        let min = (anchor + offset - size * 0.5).clamp(clip.min, clip.min.max(clip.max - size));
        Rect::from_min_size(min, size)
    };
    let mut tag = label_rect(*offset);
    if let Some(ui) = ui {
        let response = ui.interact(tag.intersect(clip), id, Sense::click_and_drag());
        if response.dragged_by(PointerButton::Primary) {
            ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
            tag = label_rect(tag.center() - anchor + response.drag_delta());
            *offset = tag.center() - anchor;
        } else if response.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::Grab);
        }
    }
    let end = tag.clamp(anchor);
    painter.extend(Shape::dashed_line(
        &[anchor, end],
        Stroke::new(1.0_f32, color),
        4.0,
        3.0,
    ));
    painter.rect_filled(tag, 4.0, Color32::from_black_alpha(220));
    painter.galley(tag.center() - galley.size() * 0.5, galley, color);
    ui.map(|_| tag.intersect(clip))
}

pub fn distance(mark: &Mark, view: ImageView, pointer: Pos2) -> f32 {
    let segment = |a: Pos2, b: Pos2| {
        let a = view.to_screen(a);
        let line = view.to_screen(b) - a;
        let t = ((pointer - a).dot(line) / line.length_sq().max(1.0e-6)).clamp(0.0, 1.0);
        pointer.distance(a + line * t)
    };
    match mark {
        Mark::Length(a, b) | Mark::Arrow(a, b) => segment(*a, *b),
        Mark::Angle(a, v, b) => segment(*a, *v).min(segment(*v, *b)),
        Mark::Cobb([a, b, c, d]) => segment(*a, *b).min(segment(*c, *d)),
        Mark::Point(p) | Mark::Text(p, _) => pointer.distance(view.to_screen(*p)),
        Mark::Outline(points) => points
            .iter()
            .zip(points.iter().cycle().skip(1))
            .map(|(&a, &b)| segment(a, b))
            .fold(f32::INFINITY, f32::min),
        Mark::Ellipse(a, b) => {
            let uv = Rect::from_two_pos(*a, *b);
            let radius = uv.size() * view.rect.size() * 0.5;
            let center = view.rect.min + uv.center().to_vec2() * view.rect.size();
            (((view.unrotate(pointer) - center) / radius).length() - 1.0).abs()
                * radius.x.min(radius.y)
        }
    }
}

pub fn crop_outline(
    painter: &Painter,
    bounds: Rect,
    plane: Plane,
    low: Vec3,
    high: Vec3,
    color: Color32,
) {
    let (u, v, _, reverse) = plane.axes();
    let top = if reverse { 1.0 - high[v] } else { low[v] };
    let bottom = if reverse { 1.0 - low[v] } else { high[v] };
    let view = ImageView::from(bounds);
    let rect = Rect::from_two_pos(
        view.to_screen(pos2(low[u], top)),
        view.to_screen(pos2(high[u], bottom)),
    );
    painter.rect_stroke(
        rect,
        0.0,
        Stroke::new(1.0_f32, color),
        epaint::StrokeKind::Inside,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{dicom::Pixels, volume::Window};

    #[test]
    fn cobb_uses_image_spacing_and_is_independent_of_click_order() {
        let [a, b, c, d] = [
            pos2(0.1, 0.1),
            pos2(0.3, 0.3),
            pos2(0.1, 0.8),
            pos2(0.3, 0.6),
        ];
        let extent = vec2(50.0, 100.0);
        let degrees = cobb_degrees([a, b, c, d], extent).unwrap();
        assert!((degrees - 126.87).abs() < 0.01);
        assert_eq!(cobb_degrees([b, a, d, c], extent), Some(degrees));
        assert_eq!(cobb_degrees([a, a, c, d], extent), None);
    }

    #[test]
    fn outline_fills_both_lobes_of_a_self_crossing_contour() {
        let outline = Mark::Outline(vec![
            pos2(0.0, 0.0),
            pos2(1.0, 1.0),
            pos2(0.0, 1.0),
            pos2(1.0, 0.0),
        ]);
        assert!((outline_area(&outline) - 0.5).abs() < 1e-4);
    }

    #[test]
    fn measures_anisotropic_pixels_and_excludes_padding_from_hu() {
        let frame = Frame {
            dimensions: [2, 2],
            pixels: Pixels::Gray(vec![-1024.0, 20.0, 40.0, 60.0].into()),
            geometry: None,
            spacing: Some([2.0, 3.0]),
            thickness: None,
            inverse: false,
            window: Some(Window::linear(40.0, 400.0)),
            hu: true,
            padding: Some([-1024.0; 2]),
        };
        let view = Image::Source(&frame, None);
        assert_eq!(view.hu(pos2(0.1, 0.1)), None);
        assert_eq!(view.hu(pos2(0.8, 0.8)), Some(60.0));
        let length = Annotation::new(
            Slice::Source(0),
            Mark::Length(pos2(0.25, 0.25), pos2(0.75, 0.75)),
            &view,
        )
        .unwrap();
        assert_eq!(length.label, "3.61 мм");
        let angle = Annotation::new(
            Slice::Source(0),
            Mark::Angle(pos2(0.75, 0.25), pos2(0.25, 0.25), pos2(0.75, 0.75)),
            &view,
        )
        .unwrap();
        assert_eq!(angle.label, "56.3°");
        assert!(
            Annotation::new(
                Slice::Source(0),
                Mark::Angle(Pos2::ZERO, Pos2::ZERO, pos2(1.0, 1.0)),
                &view
            )
            .is_none()
        );
        let ellipse = Mark::Ellipse(pos2(0.0, 0.0), pos2(1.0, 1.0));
        let stats = rasterize(&ellipse, &view);
        assert_eq!(stats.count, 3);
        assert_eq!(stats.mean, 40.0);
    }
}

impl Mark {
    pub fn points(&self)->Vec<Pos2>{
        match self {
            Self::Length(a,b)|Self::Arrow(a,b)|Self::Ellipse(a,b)=>vec![*a,*b],
            Self::Angle(a,b,c)=>vec![*a,*b,*c],
            Self::Cobb(p)=>p.to_vec(), Self::Point(p)|Self::Text(p,_)=>vec![*p],
            Self::Outline(p)=>p.clone(),
        }
    }
    pub fn with_points(&self,p:&[Pos2])->Option<Self>{
        Some(match (self,p) {
            (Self::Length(..),[a,b])=>Self::Length(*a,*b),
            (Self::Arrow(..),[a,b])=>Self::Arrow(*a,*b),
            (Self::Ellipse(..),[a,b])=>Self::Ellipse(*a,*b),
            (Self::Angle(..),[a,b,c])=>Self::Angle(*a,*b,*c),
            (Self::Cobb(_),[a,b,c,d])=>Self::Cobb([*a,*b,*c,*d]),
            (Self::Point(_),[a])=>Self::Point(*a),
            (Self::Text(_,t),[a])=>Self::Text(*a,t.clone()),
            (Self::Outline(_),p) if p.len()>=3=>Self::Outline(p.to_vec()),
            _=>return None,
        })
    }
}
