using System.Diagnostics;
using System.Globalization;
using System.Text;
using System.Text.Json;
using System.Text.RegularExpressions;
using MediaBrowser.Controller.Entities;
using MediaBrowser.Controller.Library;
using MediaBrowser.Controller.MediaEncoding;
using MediaBrowser.Model.Entities;
using Microsoft.AspNetCore.Mvc;
using Microsoft.AspNetCore.Mvc.Filters;
using Microsoft.Extensions.Caching.Memory;
using Microsoft.Extensions.Logging;

namespace Jellyfin.Plugin.RemoteTranscode;

// Jellyfin builds the dynamic VOD playlist from the container duration. In
// multi-language MKVs an alternate dub can continue well past the last video
// frame. FFmpeg cuts on video keyframes and never creates those extra segments.
internal sealed class VideoPlaylist(ILibraryManager library, IMediaEncoder encoder, ILogger<VideoPlaylist> log)
    : IAsyncActionFilter, IDisposable
{
    private readonly MemoryCache _durations = new(new MemoryCacheOptions { SizeLimit = 256 });

    public void Dispose() => _durations.Dispose();

    public async Task OnActionExecutionAsync(ActionExecutingContext context, ActionExecutionDelegate next)
    {
        if (Plugin.Instance?.Configuration.Enabled != true
            || context.ActionDescriptor.RouteValues["action"] != "GetVariantHlsVideoPlaylist")
        {
            await next().ConfigureAwait(false);
            return;
        }

        var result = await next().ConfigureAwait(false);
        if (result.Result is not FileContentResult playlist
            || !context.ActionArguments.TryGetValue("itemId", out var item) || item is not Guid id
            || (context.ActionArguments.TryGetValue("mediaSourceId", out var source) && source is string value
                && (!Guid.TryParse(value, out var sourceId) || sourceId != id)))
        {
            return;
        }

        var video = library.GetItemById<Video>(id);
        if (video is not { VideoType: VideoType.VideoFile, IsFileProtocol: true, RunTimeTicks: > 0 }
            || !string.Equals(Path.GetExtension(video.Path), ".mkv", StringComparison.OrdinalIgnoreCase))
        {
            return;
        }

        try
        {
            var file = new FileInfo(video.Path);
            var key = (file.FullName, file.Length, file.LastWriteTimeUtc);
            if (!_durations.TryGetValue(key, out long duration))
            {
                duration = await VideoDuration(video.Path, context.HttpContext.RequestAborted).ConfigureAwait(false);
                _durations.Set(key, duration, new MemoryCacheEntryOptions().SetSize(1).SetAbsoluteExpiration(TimeSpan.FromHours(1)));
            }

            if (duration > 0 && duration < video.RunTimeTicks)
            {
                playlist.FileContents = Trim(playlist.FileContents, duration);
            }
        }
        catch (Exception ex) when (!context.HttpContext.RequestAborted.IsCancellationRequested)
        {
            log.LogDebug(ex, "Using original playlist for {ItemId}", id);
        }
    }

    private async Task<long> VideoDuration(string path, CancellationToken token)
    {
        using var timeout = CancellationTokenSource.CreateLinkedTokenSource(token);
        timeout.CancelAfter(TimeSpan.FromSeconds(3));
        using var probe = Process.Start(new ProcessStartInfo(encoder.ProbePath)
        {
            ArgumentList = { "-v", "quiet", "-protocol_whitelist", "file", "-f", "matroska",
                "-select_streams", "V", "-show_entries",
                "stream=start_time:stream_tags=DURATION,_STATISTICS_WRITING_APP:format_tags=ENCODER",
                "-of", "json", "-i", path },
            UseShellExecute = false,
            RedirectStandardOutput = true
        })!;
        string output;
        try
        {
            output = await probe.StandardOutput.ReadToEndAsync(timeout.Token).ConfigureAwait(false);
            await probe.WaitForExitAsync(timeout.Token).ConfigureAwait(false);
        }
        finally
        {
            if (!probe.HasExited)
            {
                probe.Kill();
            }
        }

        // Only trust an unambiguous single video stream. MKV tags can carry
        // nanoseconds while TimeSpan accepts at most seven fractional digits.
        using var data = JsonDocument.Parse(output);
        var streams = data.RootElement.GetProperty("streams");
        if (probe.ExitCode != 0 || streams.GetArrayLength() != 1
            || !streams[0].TryGetProperty("tags", out var tags)
            || !tags.TryGetProperty("DURATION", out var tag))
        {
            return 0;
        }

        var match = Regex.Match(tag.GetString()!, @"\A(\d{2}:\d{2}:\d{2}\.\d{1,7})\d{0,2}\z");
        if (!match.Success || !TimeSpan.TryParse(match.Groups[1].Value, CultureInfo.InvariantCulture, out var duration))
        {
            return 0;
        }

        // mkvmerge track statistics survive a remux. Only subtract the
        // initial offset for FFmpeg's own end timestamp.
        if (!tags.TryGetProperty("_STATISTICS_WRITING_APP", out _)
            && data.RootElement.GetProperty("format").TryGetProperty("tags", out var format)
            && format.TryGetProperty("ENCODER", out var muxer) && muxer.GetString()!.StartsWith("Lavf", StringComparison.Ordinal)
            && streams[0].TryGetProperty("start_time", out var start)
            && double.TryParse(start.GetString(), CultureInfo.InvariantCulture, out var seconds) && seconds > 0)
        {
            duration -= TimeSpan.FromSeconds(seconds);
        }

        return duration.Ticks;
    }

    private static byte[] Trim(byte[] original, long duration)
    {
        // Preserve Jellyfin's query, init map and segment boundaries. Only
        // intervene if there is at least one entire nonexistent segment.
        var lines = Encoding.UTF8.GetString(original).Split('\n');
        for (int i = 1; i < lines.Length; i++)
        {
            if (!lines[i].StartsWith("hls1/main/", StringComparison.Ordinal))
            {
                continue;
            }

            var timing = Regex.Match(lines[i], @"&runtimeTicks=(\d+)&actualSegmentLengthTicks=(\d+)\r?$");
            if (!timing.Success || !long.TryParse(timing.Groups[1].Value, out var start)
                || !long.TryParse(timing.Groups[2].Value, out var length))
            {
                return original;
            }

            var remaining = duration - start;
            if (remaining > 0 && remaining <= length && i + 1 < lines.Length
                && lines[i + 1].StartsWith("#EXTINF:", StringComparison.Ordinal))
            {
                lines[i - 1] = FormattableString.Invariant($"#EXTINF:{TimeSpan.FromTicks(remaining).TotalSeconds:0.000000}, nodesc");
                lines[i] = lines[i][..timing.Groups[2].Index] + remaining.ToString(CultureInfo.InvariantCulture);
                return Encoding.UTF8.GetBytes(string.Join('\n', lines[..(i + 1)]) + "\n#EXT-X-ENDLIST\n");
            }
        }

        return original;
    }
}
