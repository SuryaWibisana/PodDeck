//! Small GDI+ canvas over a 32-bit bitmap. All coordinates are in 96-dpi units.
use windows::core::*;
use windows::Win32::Graphics::{Gdi::*, GdiPlus::*};
use windows::Win32::UI::WindowsAndMessaging::HICON;

pub fn startup() {
    unsafe {
        let mut tok = 0usize;
        let inp = GdiplusStartupInput { GdiplusVersion: 1, ..Default::default() };
        GdiplusStartup(&mut tok, &inp, std::ptr::null_mut());
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Align { Left, Center, Right }

#[derive(Clone, Copy)]
pub struct Rect { pub x: f32, pub y: f32, pub w: f32, pub h: f32 }
pub const fn r(x: f32, y: f32, w: f32, h: f32) -> Rect { Rect { x, y, w, h } }
impl Rect {
    pub fn has(&self, x: f32, y: f32) -> bool { x >= self.x && y >= self.y && x < self.x + self.w && y < self.y + self.h }
    pub fn grow(&self, d: f32) -> Rect { r(self.x - d, self.y - d, self.w + 2. * d, self.h + 2. * d) }
}

pub struct Canvas { pub dc: HDC, bmp: HBITMAP, old: HGDIOBJ, gb: *mut GpBitmap, g: *mut GpGraphics, s: f32, pub w: i32, pub h: i32 }

impl Canvas {
    pub fn new(w: i32, h: i32, scale: f32) -> Canvas {
        unsafe {
            let dc = CreateCompatibleDC(None);
            let bi = BITMAPINFO { bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..Default::default() }, ..Default::default() };
            let mut bits = std::ptr::null_mut();
            let bmp = CreateDIBSection(None, &bi, DIB_RGB_COLORS, &mut bits, None, 0).unwrap_or_default();
            let old = SelectObject(dc, bmp.into());
            let (mut gb, mut g) = (std::ptr::null_mut(), std::ptr::null_mut());
            // 0xE200B = PixelFormat32bppPARGB, the format UpdateLayeredWindow expects.
            GdipCreateBitmapFromScan0(w, h, w * 4, 0xE200B, Some(bits as *const u8), &mut gb);
            GdipGetImageGraphicsContext(gb as _, &mut g);
            GdipSetSmoothingMode(g, SmoothingModeAntiAlias);
            GdipSetPixelOffsetMode(g, PixelOffsetModeHalf);
            GdipSetTextRenderingHint(g, TextRenderingHintAntiAliasGridFit);
            Canvas { dc, bmp, old, gb, g, s: scale, w, h }
        }
    }
    pub fn flush(&self) { unsafe { GdipFlush(self.g, FlushIntentionSync); } }
    pub fn clear(&self, c: u32) { unsafe { GdipGraphicsClear(self.g, c); } }

    fn brush(&self, c: u32, f: impl FnOnce(*mut GpBrush)) {
        unsafe { let mut b = std::ptr::null_mut(); GdipCreateSolidFill(c, &mut b); f(b as _); GdipDeleteBrush(b as _); }
    }
    fn path(&self, q: Rect, rad: f32, f: impl FnOnce(*mut GpPath)) {
        unsafe {
            let (x, y, w, h) = (q.x * self.s, q.y * self.s, q.w * self.s, q.h * self.s);
            let d = (rad * 2. * self.s).min(w).min(h).max(0.1);
            let mut p = std::ptr::null_mut();
            GdipCreatePath(FillModeAlternate, &mut p);
            GdipAddPathArc(p, x, y, d, d, 180., 90.);
            GdipAddPathArc(p, x + w - d, y, d, d, 270., 90.);
            GdipAddPathArc(p, x + w - d, y + h - d, d, d, 0., 90.);
            GdipAddPathArc(p, x, y + h - d, d, d, 90., 90.);
            GdipClosePathFigure(p);
            f(p);
            GdipDeletePath(p);
        }
    }
    pub fn round(&self, q: Rect, rad: f32, c: u32) {
        self.path(q, rad, |p| self.brush(c, |b| unsafe { GdipFillPath(self.g, b, p); }));
    }
    pub fn outline(&self, q: Rect, rad: f32, width: f32, c: u32) {
        self.path(q, rad, |p| unsafe {
            let mut pen = std::ptr::null_mut();
            GdipCreatePen1(c, width * self.s, UnitPixel, &mut pen);
            GdipDrawPath(self.g, pen, p);
            GdipDeletePen(pen);
        });
    }
    pub fn arc(&self, q: Rect, width: f32, start: f32, sweep: f32, c: u32) {
        unsafe {
            let mut pen = std::ptr::null_mut();
            GdipCreatePen1(c, width * self.s, UnitPixel, &mut pen);
            GdipSetPenStartCap(pen, LineCapRound); GdipSetPenEndCap(pen, LineCapRound);
            GdipDrawArc(self.g, pen, q.x * self.s, q.y * self.s, q.w * self.s, q.h * self.s, start, sweep);
            GdipDeletePen(pen);
        }
    }
    pub fn poly(&self, pts: &[(f32, f32)], c: u32) {
        let v: Vec<PointF> = pts.iter().map(|p| PointF { X: p.0 * self.s, Y: p.1 * self.s }).collect();
        self.brush(c, |b| unsafe { GdipFillPolygon(self.g, b, v.as_ptr(), v.len() as i32, FillModeAlternate); });
    }
    /// One line of text, vertically centred in `q`, with an ellipsis if it does not fit.
    pub fn text(&self, t: &str, q: Rect, px: f32, bold: bool, al: Align, c: u32) {
        unsafe {
            let mut fam = std::ptr::null_mut();
            let mut style = 0;
            let name = if bold { w!("Segoe UI Semibold") } else { w!("Segoe UI") };
            if GdipCreateFontFamilyFromName(name, std::ptr::null_mut(), &mut fam) != Ok {
                if bold { style = 1; }
                if GdipCreateFontFamilyFromName(w!("Segoe UI"), std::ptr::null_mut(), &mut fam) != Ok {
                    GdipGetGenericFontFamilySansSerif(&mut fam);
                }
            }
            let mut font = std::ptr::null_mut();
            GdipCreateFont(fam, px * self.s, style, UnitPixel, &mut font);
            let mut fmt = std::ptr::null_mut();
            GdipCreateStringFormat(StringFormatFlagsNoWrap.0, 0, &mut fmt);
            GdipSetStringFormatAlign(fmt, match al { Align::Left => StringAlignmentNear, Align::Center => StringAlignmentCenter, Align::Right => StringAlignmentFar });
            GdipSetStringFormatLineAlign(fmt, StringAlignmentCenter);
            GdipSetStringFormatTrimming(fmt, StringTrimmingEllipsisCharacter);
            let rc = RectF { X: q.x * self.s, Y: q.y * self.s, Width: q.w * self.s, Height: q.h * self.s };
            let h = HSTRING::from(t);
            self.brush(c, |b| { GdipDrawString(self.g, &h, h.len() as i32, font, &rc, fmt, b); });
            GdipDeleteStringFormat(fmt); GdipDeleteFont(font); GdipDeleteFontFamily(fam);
        }
    }
    pub fn bolt(&self, cx: f32, cy: f32, k: f32, c: u32) {
        let p = [(1.5, -7.), (-4.5, 1.2), (-0.6, 1.2), (-1.5, 7.), (4.5, -1.4), (0.6, -1.4)];
        self.poly(&p.map(|(x, y)| (cx + x * k, cy + y * k)), c);
    }
    pub fn icon(&self) -> HICON {
        unsafe { self.flush(); let mut h = HICON::default(); GdipCreateHICONFromBitmap(self.gb, &mut h); h }
    }
}
impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            GdipDeleteGraphics(self.g); GdipDisposeImage(self.gb as _);
            SelectObject(self.dc, self.old); let _ = DeleteObject(self.bmp.into()); let _ = DeleteDC(self.dc);
        }
    }
}
