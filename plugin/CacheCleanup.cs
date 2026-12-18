using System.Diagnostics;
using System.Globalization;
using MediaBrowser.Common.Configuration;
using MediaBrowser.Model.Tasks;

namespace Jellyfin.Plugin.RemoteTranscode;

public sealed class CacheCleanup(IConfigurationManager settings) : IScheduledTask
{
    public string Name => "Clean Remote Transcode cache";
    public string Key => "RemoteTranscodeCacheCleanup";
    public string Category => "Maintenance";
    public string Description => "Remove expired and over-budget segments from the Remote Transcode cache.";

    public IEnumerable<TaskTriggerInfo> GetDefaultTriggers()
    {
        yield return new TaskTriggerInfo
        {
            Type = TaskTriggerInfoType.IntervalTrigger,
            IntervalTicks = TimeSpan.FromHours(1).Ticks
        };
    }

    public async Task ExecuteAsync(IProgress<double> progress, CancellationToken cancellationToken)
    {
        var directory = settings.GetTranscodePath();
        if (Plugin.Instance?.Configuration is not { } config || !Directory.Exists(Path.Combine(directory, ".jrt-cache")))
        {
            return;
        }

        // Use the same directory lock and eviction policy as playback.
        using var process = Process.Start(new ProcessStartInfo(Plugin.Bridge)
        {
            UseShellExecute = false,
            ArgumentList = { "prune", directory, config.MaxCacheSizeGiB.ToString(CultureInfo.InvariantCulture),
                config.CacheRetentionMinutes.ToString(CultureInfo.InvariantCulture) }
        })!;
        await process.WaitForExitAsync(cancellationToken).ConfigureAwait(false);
        if (process.ExitCode != 0)
        {
            throw new IOException("Remote Transcode cache cleanup failed.");
        }
    }
}
