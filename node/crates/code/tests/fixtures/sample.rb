require "json"

MAX_ITEMS = 10

module Billing
  RATE = 5

  # A ledger.
  class Ledger < Base
    LIMIT = 3

    def initialize(name)
      @name = name
    end

    # Totals.
    def total(items)
      items.sum
    end

    def self.build
      new("x")
    end
  end
end

# Top-level helper.
def resolve_remreas_hourkclean(items, limit = MAX_ITEMS)
  items.first(limit).compact
end
