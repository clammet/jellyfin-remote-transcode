using System.Diagnostics;
using Microsoft.AspNetCore.Mvc;
using Microsoft.AspNetCore.Mvc.Filters;
using Microsoft.Extensions.Logging;

namespace Jellyfin.Plugin.RemoteTranscode;

// Jellyfin supplies the player with a separate subtitle response, even when
// video segments are cached or the player switches tracks during playback.
internal sealed class AssSubtitles(ILogger<AssSubtitles> log) : IAsyncActionFilter
{
    public async Task OnActionExecutionAsync(ActionExecutingContext context, ActionExecutionDelegate next)
    {
        var result = await next().ConfigureAwait(false);
        if (Plugin.Instance?.Configuration is not { Enabled: true, SimplifyAssEffects: true } config
            || context.ActionDescriptor.RouteValues["controller"] != "Subtitle"
            || context.ActionDescriptor.RouteValues["action"] is not ("GetSubtitle" or "GetSubtitleWithTicks")
            || result.Result is not FileStreamResult file)
        {
            return;
        }

        // The controller lets the legacy query parameter override the route.
        context.ActionArguments.TryGetValue("format", out var format);
        context.ActionArguments.TryGetValue("routeFormat", out var route);
        if (!string.Equals((format ?? route) as string, "ass", StringComparison.OrdinalIgnoreCase))
        {
            return;
        }

        if (config.SimplifyAssSelectedOnly)
        {
            // The same URL can return different tracks, even for one user.
            context.HttpContext.Response.Headers.CacheControl = "private, no-store";
            var deviceId = context.HttpContext.User.FindFirst("Jellyfin-DeviceId")?.Value;
            if (string.IsNullOrWhiteSpace(deviceId)
                || config.SimplifyAssDeviceIds?.Contains(deviceId, StringComparer.Ordinal) != true)
            {
                return;
            }
        }

        var aborted = context.HttpContext.RequestAborted;
        await using var source = file.FileStream;
        try
        {
            if (!config.ValidEndpoint || !(config.HasSavedKey || config.HasEnvironmentKey))
            {
                throw new InvalidOperationException("Missing Remote Transcode worker or key.");
            }

            using var timeout = CancellationTokenSource.CreateLinkedTokenSource(aborted);
            timeout.CancelAfter(TimeSpan.FromSeconds(20));
            using var bridge = Process.Start(new ProcessStartInfo(Plugin.Bridge, $"strip-ass {config.BridgeArguments(null)}")
            {
                UseShellExecute = false,
                RedirectStandardInput = true,
                RedirectStandardOutput = true
            })!;
            try
            {
                // The bridge consumes the whole track before returning any bytes.
                await source.CopyToAsync(bridge.StandardInput.BaseStream, timeout.Token).ConfigureAwait(false);
                bridge.StandardInput.Close();
                var filtered = new MemoryStream();
                await bridge.StandardOutput.BaseStream.CopyToAsync(filtered, timeout.Token).ConfigureAwait(false);
                await bridge.WaitForExitAsync(timeout.Token).ConfigureAwait(false);
                if (bridge.ExitCode != 0)
                {
                    throw new IOException("ASS subtitle bridge failed. Check the worker connection and version.");
                }

                filtered.Position = 0;
                file.FileStream = filtered;
            }
            finally
            {
                if (!bridge.HasExited)
                {
                    bridge.Kill();
                }
            }
        }
        catch (Exception ex) when (!aborted.IsCancellationRequested)
        {
            // Sending the unfiltered track on failure can crash the player.
            log.LogWarning(ex, "Could not simplify ASS subtitles");
            result.Result = new StatusCodeResult(503);
        }
    }
}
