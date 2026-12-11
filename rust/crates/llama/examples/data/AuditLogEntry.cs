using System;

namespace Security.Audit
{
    public record AuditLogEntry(
        Guid Id,
        DateTime At,
        string UserName,
        string Action,
        string TargetType,
        string TargetId,
        string? Details);
}
