using System;

namespace Acme.Billing
{
    /// <summary>An invoice.</summary>
    public class Invoice : IDisposable
    {
        public const int Max = 10;
        public string Id { get; set; }
        public Invoice(string id) { Id = id; }
        public decimal Total(int n) { return 0; }
        public void Dispose() { }
    }

    public interface IPayable { void Pay(); }

    public struct Money { public int Cents; }

    public enum Status { Open, Closed }

    public record Person(string Name);
}
