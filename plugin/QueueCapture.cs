using MediaBrowser.Model.Session;
using Microsoft.AspNetCore.Mvc.Filters;
using Microsoft.Extensions.Caching.Memory;

namespace Jellyfin.Plugin.RemoteTranscode;

// Jellyfin 12.4 copies NowPlayingQueue to SessionInfo on playback stop.
// Capture the next ID on the already authorized, model-bound request instead.
internal sealed class QueueCapture : IActionFilter, IDisposable
{
    private readonly MemoryCache _next = new(new MemoryCacheOptions { SizeLimit = 1024 });

    public void OnActionExecuting(ActionExecutingContext context)
    {
        if (Plugin.Instance?.Configuration is not { Enabled: true, PredictiveTranscode: true }
            || context.ActionArguments.Values.OfType<PlaybackProgressInfo>().FirstOrDefault() is not
                { PlaySessionId: { Length: > 0 } session, NowPlayingQueue: { } queue } info
            || !Guid.TryParse(context.HttpContext.User.FindFirst("Jellyfin-UserId")?.Value, out var user))
        {
            return;
        }

        var index = Array.FindIndex(queue, item => item?.Id == info.ItemId &&
            (string.IsNullOrEmpty(info.PlaylistItemId) || info.PlaylistItemId == item.PlaylistItemId));
        var key = (user, session, info.ItemId);
        if (index >= 0 && index + 1 < queue.Length && queue[index + 1] is { } next)
        {
            _next.Set(key, next.Id, new MemoryCacheEntryOptions().SetSize(1).SetAbsoluteExpiration(TimeSpan.FromHours(12)));
        }
        else
        {
            _next.Remove(key);
        }
    }

    public Guid? Next(Guid user, string session, Guid item) => _next.Get<Guid?>((user, session, item));
    public void OnActionExecuted(ActionExecutedContext context) { }
    public void Dispose() => _next.Dispose();
}
