using System.Diagnostics;
using Microsoft.AspNetCore.Http;
using Microsoft.Extensions.Logging;

namespace Web.Infrastructure
{
    public class RequestTimingMiddleware
    {
        private const int SlowMilliseconds = 500;
        private readonly RequestDelegate _next;
        private readonly ILogger<RequestTimingMiddleware> _log;

        public RequestTimingMiddleware(RequestDelegate next, ILogger<RequestTimingMiddleware> log)
        {
            _next = next;
            _log = log;
        }

        public async Task InvokeAsync(HttpContext context)
        {
            var watch = Stopwatch.StartNew();
            context.Response.OnStarting(() =>
            {
                context.Response.Headers["X-Elapsed-Ms"] = watch.ElapsedMilliseconds.ToString();
                return Task.CompletedTask;
            });

            try
            {
                await _next(context);
            }
            finally
            {
                watch.Stop();
                if (watch.ElapsedMilliseconds > SlowMilliseconds)
                {
                    _log.LogWarning("Slow request {Method} {Path} took {Elapsed} ms (status {Status})",
                        context.Request.Method, context.Request.Path, watch.ElapsedMilliseconds,
                        context.Response.StatusCode);
                }
            }
        }
    }
}
