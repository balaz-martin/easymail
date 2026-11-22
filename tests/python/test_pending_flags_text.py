"""Report of offline read/star changes applied when online again (§6.4)."""

from easymail.ui.main_window import pending_flags_text


def test_plain_success():
    assert pending_flags_text({"applied": 3}) == "Na server bylo odesláno 3 změn stavu zpráv provedených offline."


def test_conflicts_name_the_messages_and_nothing_is_hidden():
    text = pending_flags_text({
        "applied": 1, "already": 2, "failed": 1, "remaining": 4,
        "conflicts": [{"subject": "Faktura"}, {"subject": ""}],
    })
    assert "2 změn už na serveru bylo" in text
    assert "2 zpráv mezitím jiný program nebo zařízení smazal či přesunul" in text
    assert "„Faktura“, „bez předmětu“" in text
    assert "1 změn server nepřijal" in text and "Čeká ještě 4 změn" in text


def test_long_conflict_lists_are_shortened():
    text = pending_flags_text({"conflicts": [{"subject": f"S{i}"} for i in range(8)]})
    assert "„S4“ a další (3)" in text and "S5" not in text
