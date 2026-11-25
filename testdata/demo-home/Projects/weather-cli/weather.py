"""Print a short forecast from the National Weather Service API."""
import argparse
import json
import urllib.request

POINT = "https://api.weather.gov/points/37.8044,-122.2712"


def forecast(days: int) -> list[str]:
    with urllib.request.urlopen(POINT) as r:
        url = json.load(r)["properties"]["forecast"]
    with urllib.request.urlopen(url) as r:
        periods = json.load(r)["properties"]["periods"]
    return [f"{p['name']}: {p['shortForecast']}, {p['temperature']}°{p['temperatureUnit']}" for p in periods[: days * 2]]


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--days", type=int, default=2)
    print("\n".join(forecast(parser.parse_args().days)))
