use crate::{
    ui::{self, Screen},
    usage::State,
};
use embassy_time::Timer;
use embedded_graphics::{pixelcolor::Rgb565, prelude::*};
use embedded_hal_async::spi::SpiBus;
use esp_hal::{
    Async,
    gpio::Output,
    spi::{Error, master::Spi},
};

const WIDTH: usize = 240;
const HEIGHT: usize = 240;
const ROWS: usize = 8;

pub struct Display {
    spi: Spi<'static, Async>,
    cs: Output<'static>,
    dc: Output<'static>,
    strip: Strip,
}

impl Display {
    pub async fn new(
        spi: Spi<'static, Async>,
        cs: Output<'static>,
        dc: Output<'static>,
        mut reset: Output<'static>,
    ) -> Result<Self, Error> {
        Timer::after_millis(20).await;
        reset.set_high();
        Timer::after_millis(120).await;

        let mut display = Self {
            spi,
            cs,
            dc,
            strip: Strip {
                y: 0,
                pixels: [0; WIDTH * ROWS * 2],
            },
        };
        display.command(0x11, &[]).await?;
        Timer::after_millis(120).await;
        display.command(0x3a, &[0x55]).await?;
        display.command(0x36, &[0x00]).await?;
        display.command(0x21, &[]).await?;
        display.command(0x29, &[]).await?;
        Ok(display)
    }

    pub async fn draw(&mut self, screen: Screen, state: &State) -> Result<(), Error> {
        self.command(0x2a, &[0, 0, 0, (WIDTH - 1) as u8]).await?;
        for y in (0..HEIGHT).step_by(ROWS) {
            self.strip.y = y as i32;
            self.strip.pixels.fill(0);
            let Ok(()) = ui::draw(&mut self.strip, screen, state);
            self.command(0x2b, &[0, y as u8, 0, (y + ROWS - 1) as u8])
                .await?;
            self.command(0x2c, &[]).await?;
            self.dc.set_high();
            self.cs.set_low();
            let result = SpiBus::write(&mut self.spi, &self.strip.pixels).await;
            self.cs.set_high();
            result?;
        }
        Ok(())
    }

    async fn command(&mut self, command: u8, data: &[u8]) -> Result<(), Error> {
        self.dc.set_low();
        self.cs.set_low();
        let result = SpiBus::write(&mut self.spi, &[command]).await;
        self.cs.set_high();
        result?;
        if !data.is_empty() {
            self.dc.set_high();
            self.cs.set_low();
            let result = SpiBus::write(&mut self.spi, data).await;
            self.cs.set_high();
            result?;
        }
        Ok(())
    }
}

// Render eight rows at a time to leave RAM for TLS on the ESP32.
struct Strip {
    y: i32,
    pixels: [u8; WIDTH * ROWS * 2],
}

impl OriginDimensions for Strip {
    fn size(&self) -> Size {
        Size::new(WIDTH as u32, HEIGHT as u32)
    }
}

impl DrawTarget for Strip {
    type Color = Rgb565;
    type Error = core::convert::Infallible;

    fn draw_iter<I>(&mut self, pixels: I) -> Result<(), Self::Error>
    where
        I: IntoIterator<Item = Pixel<Rgb565>>,
    {
        for Pixel(Point { x, y }, color) in pixels {
            let row = y - self.y;
            if (0..WIDTH as i32).contains(&x) && (0..ROWS as i32).contains(&row) {
                let index = 2 * (row as usize * WIDTH + x as usize);
                self.pixels[index..index + 2].copy_from_slice(&color.into_storage().to_be_bytes());
            }
        }
        Ok(())
    }
}

pub const BMP_SIZE: usize = 54 + WIDTH * HEIGHT * 3;

pub async fn write_bmp<W: embedded_io_async::Write>(
    out: &mut W,
    screen: Screen,
    state: &State,
) -> Result<(), W::Error> {
    let mut header = [0; 54];
    header[..2].copy_from_slice(b"BM");
    header[2..6].copy_from_slice(&(BMP_SIZE as u32).to_le_bytes());
    header[10] = 54;
    header[14] = 40;
    header[18..22].copy_from_slice(&(WIDTH as i32).to_le_bytes());
    header[22..26].copy_from_slice(&(-(HEIGHT as i32)).to_le_bytes());
    header[26] = 1;
    header[28] = 24;
    out.write_all(&header).await?;

    let mut strip = Strip {
        y: 0,
        pixels: [0; WIDTH * ROWS * 2],
    };
    let mut bgr = [0; WIDTH * ROWS * 3];
    for y in (0..HEIGHT).step_by(ROWS) {
        strip.y = y as i32;
        strip.pixels.fill(0);
        let Ok(()) = ui::draw(&mut strip, screen, state);
        for (pixel, dest) in strip.pixels.chunks_exact(2).zip(bgr.chunks_exact_mut(3)) {
            let raw = embedded_graphics::pixelcolor::raw::RawU16::new(u16::from_be_bytes([
                pixel[0], pixel[1],
            ]));
            let color = Rgb565::from(raw);
            dest.copy_from_slice(&[color.b() << 3, color.g() << 2, color.r() << 3]);
        }
        out.write_all(&bgr).await?;
    }
    Ok(())
}
