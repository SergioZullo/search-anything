using System;
using System.Collections.Generic;
using System.Data;
using System.Linq;
using System.Threading;
using System.Threading.Tasks;
using Dapper;

namespace Crm.Data
{
    public class CustomerRepository : ICustomerRepository
    {
        private readonly IDbConnectionFactory _connections;

        public CustomerRepository(IDbConnectionFactory connections) => _connections = connections;

        public async Task<Customer?> GetAsync(Guid id, CancellationToken ct)
        {
            using var db = await _connections.OpenAsync(ct);
            return await db.QuerySingleOrDefaultAsync<Customer>(
                new CommandDefinition("SELECT * FROM customers WHERE id = @id AND deleted_at IS NULL",
                    new { id }, cancellationToken: ct));
        }

        public async Task<IReadOnlyList<Customer>> SearchAsync(string text, int take, CancellationToken ct)
        {
            using var db = await _connections.OpenAsync(ct);
            var rows = await db.QueryAsync<Customer>(
                new CommandDefinition(
                    @"SELECT * FROM customers
                      WHERE deleted_at IS NULL AND (name ILIKE @pattern OR email ILIKE @pattern)
                      ORDER BY name
                      LIMIT @take",
                    new { pattern = "%" + text + "%", take }, cancellationToken: ct));
            return rows.ToList();
        }

        public async Task AddAsync(Customer customer, CancellationToken ct)
        {
            using var db = await _connections.OpenAsync(ct);
            await db.ExecuteAsync(new CommandDefinition(
                "INSERT INTO customers (id, name, email, country) VALUES (@Id, @Name, @Email, @Country)",
                customer, cancellationToken: ct));
        }

        // Customers are never removed from the table; they are hidden so old invoices keep their names.
        public async Task SoftDeleteAsync(Guid id, CancellationToken ct)
        {
            using var db = await _connections.OpenAsync(ct);
            await db.ExecuteAsync(new CommandDefinition(
                "UPDATE customers SET deleted_at = now() WHERE id = @id", new { id }, cancellationToken: ct));
        }
    }
}
