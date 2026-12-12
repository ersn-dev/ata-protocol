"""Honest runner: one driver session, one `execute` with every assigned scenario."""

import client

req = client.request()
try:
    driver = client.Driver(req["driver"], req["side"])
    result = driver.execute(req["scenarios"])
    driver.close()
except (OSError, RuntimeError, ValueError, KeyError) as exc:
    client.refuse(str(exc))
else:
    client.reply(driver, result["observations"], result["failures"])
