using System;
using System.Runtime.InteropServices;

namespace VoiceMikonCSharp.Shell;

/// <summary>
/// 分层窗口的"表面"上传：给 layered 窗口传一张近乎全透明的 surface。
///
/// <para>⚠ <b>为什么必须有它</b>：Windows 对 layered 窗口是<b>逐像素</b>看
/// surface 的 alpha 决定命中的。挂上 <c>WS_EX_LAYERED</c> 但<b>不传 surface</b>，
/// surface 处处 alpha=0 → 系统认为整个窗口都是透明的 →
/// 连 WebView2 画出来的那颗球也一起算成透明 →
/// <b>鼠标点不中、拖不动</b>（本项目在 csharp 分支踩过：胶囊整个点不到，
/// 只能靠热键操作）。</para>
///
/// <para><b>解法</b>：上传一张整窗 alpha=1（1/255）的黑色 surface。
/// <list type="bullet">
/// <item><b>命中</b>：整窗都算"本窗口"，形状交给 <c>SetWindowRgn</c> 去表达 ——
/// 透明区域照样点击穿透到下层应用。</item>
/// <item><b>视觉</b>：1/255 的黑几乎看不出来（实测半透明卡片从 (15,15,255)
/// 变成 (15,15,254)，蓝通道差 1）。</item>
/// </list></para>
///
/// <para><b>为什么用黑色</b>：surface 的颜色会参与 WebView2 半透明元素的混合
/// （DComp 内容盖在 surface 之上，底下就是 surface 的颜色）。黑色让混合结果
/// 只暗一点点；换成任何有彩色都会把界面染色。</para>
///
/// <para>✅ <b>重传是安全的</b>（2026-12-04 实测，纠正旧记述）：旧注释写的是
/// "重传会吞掉 WebView2 的画面（DWM 按新 surface 重新裁剪子窗口，而 WebView2 不会
/// 主动重绘）→ 只在窗口尺寸变化时重传"——<b>实测不成立</b>。用与 <see cref="Upload"/>
/// 逐字相同的参数直接调 <c>UpdateLayeredWindow</c> 重传 5 次、每次在
/// 0/50/200/500/1000ms 采样球区域，<b>全部保持红色</b>，黑样本 0。
/// 所以调用方（<c>WebViewForm.EnsureTransparentSurface</c>）每次显示前都传是安全的。</para>
///
/// <para>翻译自 voice-mikon/src/voice_mikon/win32/api.py 的
/// <c>upload_transparent_surface</c>。</para>
/// </summary>
public static class LayeredSurface
{
    /// <summary>整窗 alpha：1/255 —— 命中上"算本窗口"，视觉上几乎看不见。</summary>
    private const byte SurfaceAlpha = 1;

    /// <summary>
    /// 给分层窗口上传一张近乎全透明的 surface。
    /// </summary>
    /// <param name="hwnd">窗口句柄（必须已带 <c>WS_EX_LAYERED</c>）。</param>
    /// <param name="alpha">整窗 alpha（0..255）；默认 1。</param>
    /// <returns>成功返回 true。</returns>
    public static bool Upload(IntPtr hwnd, byte alpha = SurfaceAlpha)
    {
        if (hwnd == IntPtr.Zero)
        {
            return false;
        }

        if (!NativeMethods.GetWindowRect(hwnd, out NativeMethods.RECT rect))
        {
            return false;
        }

        int width = rect.Width;
        int height = rect.Height;
        if (width <= 0 || height <= 0)
        {
            return false;
        }

        IntPtr screenDc = NativeMethods.GetDC(IntPtr.Zero);
        if (screenDc == IntPtr.Zero)
        {
            return false;
        }

        IntPtr memDc = IntPtr.Zero;
        IntPtr bitmap = IntPtr.Zero;
        IntPtr oldObject = IntPtr.Zero;

        try
        {
            var info = new NativeMethods.BITMAPINFO
            {
                bmiHeader = new NativeMethods.BITMAPINFOHEADER
                {
                    biSize = Marshal.SizeOf<NativeMethods.BITMAPINFOHEADER>(),
                    biWidth = width,
                    biHeight = -height, // 负数 = 自上而下，和屏幕坐标一致
                    biPlanes = 1,
                    biBitCount = 32,
                    biCompression = 0, // BI_RGB
                },
            };

            IntPtr bits;
            bitmap = NativeMethods.CreateDIBSection(screenDc, ref info, 0, out bits, IntPtr.Zero, 0);
            if (bitmap == IntPtr.Zero || bits == IntPtr.Zero)
            {
                return false;
            }

            memDc = NativeMethods.CreateCompatibleDC(screenDc);
            if (memDc == IntPtr.Zero)
            {
                return false;
            }

            oldObject = NativeMethods.SelectObject(memDc, bitmap);

            // BGRA 每像素四字节：[B,G,R,A]；RGB 全 0（黑），A 统一。
            // 一次填满，别逐像素写。
            byte[] pixels = new byte[width * height * 4];
            for (int i = 3; i < pixels.Length; i += 4)
            {
                pixels[i] = alpha;
            }

            Marshal.Copy(pixels, 0, bits, pixels.Length);

            var src = new NativeMethods.POINT { X = 0, Y = 0 };
            var dst = new NativeMethods.POINT { X = rect.Left, Y = rect.Top };
            var size = new NativeMethods.SIZE { cx = width, cy = height };

            // ⚠ 四个参数的位置别搞反（照 Python 版 api.py 的
            // BLENDFUNCTION(AC_SRC_OVER, 0, 255, AC_SRC_ALPHA)）：
            //   BlendOp             = AC_SRC_OVER (0)
            //   BlendFlags          = 0
            //   SourceConstantAlpha = 255
            //   AlphaFormat         = AC_SRC_ALPHA (1)
            //
            // AlphaFormat 写成非法的值（比如 255）→ 系统**忽略源位图的 alpha 通道**，
            // 把整张 surface 当成完全不透明 → 窗口变成一块纯黑，
            // WebView2 的内容被压在下面（症状：胶囊周围一圈黑边 / 整个窗口黑黢黢）。
            var blend = new NativeMethods.BLENDFUNCTION
            {
                BlendOp = NativeMethods.AC_SRC_OVER,
                BlendFlags = 0,
                SourceConstantAlpha = 255,
                AlphaFormat = NativeMethods.AC_SRC_ALPHA,
            };

            return NativeMethods.UpdateLayeredWindow(
                hwnd,
                screenDc,
                ref dst,
                ref size,
                memDc,
                ref src,
                0,
                ref blend,
                NativeMethods.ULW_ALPHA);
        }
        catch (Exception)
        {
            return false;
        }
        finally
        {
            // 位图被选进内存 DC 后不能直接删（删不掉），先选回原来的。
            if (memDc != IntPtr.Zero && oldObject != IntPtr.Zero)
            {
                NativeMethods.SelectObject(memDc, oldObject);
            }

            if (bitmap != IntPtr.Zero)
            {
                NativeMethods.DeleteObject(bitmap);
            }

            if (memDc != IntPtr.Zero)
            {
                NativeMethods.DeleteDC(memDc);
            }

            NativeMethods.ReleaseDC(IntPtr.Zero, screenDc);
        }
    }
}
